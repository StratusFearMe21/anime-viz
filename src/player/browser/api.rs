use std::io::Cursor;

use bevy::tasks::futures_lite::future::try_zip;
use js_sys::{ArrayBuffer, Reflect, Uint8Array, decode_uri_component};
use oscili_web_schema::{ErrorReport, ImportComplete, ImportError, ImportRequest};
use serde::de::DeserializeOwned;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AudioBuffer, Headers, OfflineAudioContext, ReadableStreamDefaultReader, RequestCache,
    RequestInit, Response,
};

use super::*;

pub(super) async fn list_songs() -> Result<Vec<SongListEntry>, String> {
    let options = RequestInit::new();
    options.set_cache(RequestCache::NoStore);
    let response = request("/songs", &options).await?;
    let bytes = response_bytes(&response).await?;
    parse_json(&Uint8Array::new(&bytes).to_vec())
}

pub(super) async fn import_song(
    url: String,
    mut on_progress: impl FnMut(ImportProgress),
) -> Result<ImportComplete, String> {
    let body = serde_json::to_string(&ImportRequest { url }).map_err(|error| error.to_string())?;
    let headers = Headers::new().map_err(js_error)?;
    headers
        .set("Content-Type", "application/json")
        .map_err(js_error)?;
    headers
        .set("Accept", "text/event-stream")
        .map_err(js_error)?;
    let options = RequestInit::new();
    options.set_method("POST");
    options.set_headers_headers(&headers);
    options.set_body_opt_str(Some(&body));
    let response = request("/songs/youtube", &options).await?;
    let is_event_stream = response
        .headers()
        .get("Content-Type")
        .map_err(js_error)?
        .is_some_and(|value| value.starts_with("text/event-stream"));
    let body = response
        .body()
        .filter(|_| is_event_stream)
        .ok_or("Expected a progress stream from the server.")?;
    let reader = body
        .get_reader()
        .unchecked_into::<ReadableStreamDefaultReader>();
    let result = read_import_events(&reader, &mut on_progress).await;
    let _ = JsFuture::from(reader.cancel()).await;
    reader.release_lock();
    result
}

async fn read_import_events(
    reader: &ReadableStreamDefaultReader,
    on_progress: &mut impl FnMut(ImportProgress),
) -> Result<ImportComplete, String> {
    let mut stream = ImportStream {
        first_line: true,
        ..default()
    };
    loop {
        let chunk = JsFuture::from(reader.read()).await.map_err(js_error)?;
        let done = Reflect::get(&chunk, &JsValue::from_str("done"))
            .map_err(js_error)?
            .as_bool()
            .unwrap_or(false);
        if !done {
            let value = Reflect::get(&chunk, &JsValue::from_str("value")).map_err(js_error)?;
            stream.buffer.extend(Uint8Array::new(&value).to_vec());
        }
        if let Some(complete) = stream.read_events(done, on_progress)? {
            return Ok(complete);
        }
        if done {
            return Err("The progress stream ended before the import finished.".into());
        }
    }
}

// Parse lines after buffering bytes, since a fetch chunk can split CRLF,
// a UTF-8 character, or any other part of an SSE event.
#[derive(Default)]
struct ImportStream {
    buffer: Vec<u8>,
    event: Vec<u8>,
    data: Vec<u8>,
    first_line: bool,
}

impl ImportStream {
    fn read_events(
        &mut self,
        done: bool,
        on_progress: &mut impl FnMut(ImportProgress),
    ) -> Result<Option<ImportComplete>, String> {
        let mut consumed = 0;
        while let Some(end) = self.buffer[consumed..]
            .iter()
            .position(|byte| matches!(byte, b'\r' | b'\n'))
            .map(|end| consumed + end)
        {
            let is_cr = self.buffer[end] == b'\r';
            if !done && is_cr && end + 1 == self.buffer.len() {
                break;
            }
            let mut line = &self.buffer[consumed..end];
            consumed = end + 1 + usize::from(is_cr && self.buffer.get(end + 1) == Some(&b'\n'));
            if std::mem::take(&mut self.first_line) {
                line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
            }
            if line.is_empty() {
                if !self.data.is_empty() {
                    let data = &self.data[..self.data.len() - 1];
                    match self.event.as_slice() {
                        b"progress" => on_progress(parse_json(data)?),
                        b"complete" => return parse_json(data).map(Some),
                        b"error" => {
                            return Err(error_report(parse_json::<ImportError>(data)?.error));
                        }
                        _ => {}
                    }
                }
                self.event.clear();
                self.data.clear();
                continue;
            }
            let (field, value) = match line.iter().position(|byte| *byte == b':') {
                Some(colon) => (&line[..colon], &line[colon + 1..]),
                None => (line, &[][..]),
            };
            let value = value.strip_prefix(b" ").unwrap_or(value);
            match field {
                b"event" => {
                    self.event.clear();
                    self.event.extend_from_slice(value);
                }
                b"data" => {
                    self.data.extend_from_slice(value);
                    self.data.push(b'\n');
                }
                _ => {}
            }
        }
        self.buffer.drain(..consumed);
        Ok(None)
    }
}

pub(super) async fn load_song(title: String, audio_url: &str, midi_url: &str) -> SongSelection {
    let (audio, midi_bytes) = try_zip(download(audio_url), download(midi_url)).await?;
    let midi_name = media_name(midi_url);
    let sequence = midi::MidiSequence::parse(&Uint8Array::new(&midi_bytes).to_vec())
        .map_err(|error| format!("Could not read MIDI {midi_name}. {error}"))?;

    // Decode to a common rate with an offline context, preserving the source
    // timeline used by MIDI without requiring audio output or user activation.
    let audio_context =
        OfflineAudioContext::new_with_number_of_channels_and_length_and_sample_rate(1, 1, 48_000.0)
            .map_err(js_error)?;
    let decoded = JsFuture::from(audio_context.decode_audio_data(&audio).map_err(js_error)?)
        .await
        .map_err(|error| format!("Could not decode the song audio. {}", js_error(error)))?
        .unchecked_into::<AudioBuffer>();
    let sample = AudioSource {
        bytes: float_wave(&decoded)?.into(),
    };
    Ok(LoadedSong {
        path: PathBuf::from(title),
        sample,
        duration_seconds: decoded.duration(),
        midi: Ok(Some(PreparedCompanion {
            path: PathBuf::from(midi_name),
            data: Arc::new(MidiPlaybackData::new(sequence)),
        })),
    })
}

// Package the decoded samples for Bevy's existing AudioSource and AudioSink.
fn float_wave(audio: &AudioBuffer) -> Result<Vec<u8>, String> {
    const BLOCK_FRAMES: usize = 4096;
    let channels = audio.number_of_channels();
    let frames = audio.length();
    let size = u64::from(frames) * u64::from(channels) * 4 + 68;
    if !(1..=2).contains(&channels) || frames == 0 || size > u64::from(u32::MAX) {
        return Err("Expected a nonempty mono or stereo song that fits in a WAV file.".into());
    }
    let spec = hound::WavSpec {
        channels: channels as u16,
        sample_rate: audio.sample_rate() as u32,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size as usize)
        .map_err(|error| error.to_string())?;
    let mut writer =
        hound::WavWriter::new(Cursor::new(&mut bytes), spec).map_err(|error| error.to_string())?;
    let mut planes = [[0.0; BLOCK_FRAMES]; 2];
    let planes = &mut planes[..channels as usize];
    for start in (0..frames).step_by(BLOCK_FRAMES) {
        let length = (frames - start).min(BLOCK_FRAMES as u32) as usize;
        for (channel, plane) in planes.iter_mut().enumerate() {
            audio
                .copy_from_channel_with_start_in_channel(
                    &mut plane[..length],
                    channel as i32,
                    start,
                )
                .map_err(js_error)?;
        }
        for frame in 0..length {
            for plane in planes.iter() {
                writer
                    .write_sample(plane[frame])
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    writer.finalize().map_err(|error| error.to_string())?;
    Ok(bytes)
}

pub(super) async fn thumbnail(url: &str) -> Result<egui::ColorImage, String> {
    let buffer = download(url).await?;
    let bytes = Uint8Array::new(&buffer).to_vec();
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
        .map_err(|error| error.to_string())?
        .into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        size,
        image.as_raw(),
    ))
}

pub(super) fn media_name(url: &str) -> String {
    let name = url.rsplit('/').next().unwrap_or(url);
    decode_uri_component(name)
        .ok()
        .and_then(|name| name.as_string())
        .unwrap_or_else(|| name.to_owned())
}

async fn download(url: &str) -> Result<ArrayBuffer, String> {
    let response = request(url, &RequestInit::new()).await?;
    response_bytes(&response).await
}

async fn response_bytes(response: &Response) -> Result<ArrayBuffer, String> {
    Ok(JsFuture::from(response.array_buffer().map_err(js_error)?)
        .await
        .map_err(js_error)?
        .unchecked_into())
}

async fn request(url: &str, options: &RequestInit) -> Result<Response, String> {
    let window = web_sys::window().ok_or("Browser window is unavailable.")?;
    let response = JsFuture::from(window.fetch_with_str_and_init(url, options))
        .await
        .map_err(js_error)?
        .unchecked_into::<Response>();
    if response.ok() {
        return Ok(response);
    }
    if let Ok(bytes) = response_bytes(&response).await
        && let Ok(report) = parse_json::<ErrorReport>(&Uint8Array::new(&bytes).to_vec())
    {
        return Err(error_report(report));
    }
    Err(format!("HTTP {} for {url}", response.status()))
}

fn parse_json<T: DeserializeOwned>(data: &[u8]) -> Result<T, String> {
    serde_json::from_slice(data).map_err(|error| format!("Invalid server response. {error}"))
}

fn error_report(report: ErrorReport) -> String {
    if report.chain.is_empty() {
        "The server could not complete the request.".into()
    } else {
        report.chain.join(" · ")
    }
}

fn js_error(error: JsValue) -> String {
    error
        .dyn_ref::<js_sys::Error>()
        .and_then(|error| error.message().as_string())
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}
