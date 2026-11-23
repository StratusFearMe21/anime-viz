use std::fmt::Debug;

use oscili_web_schema::{
    ErrorReport, ImportComplete, ImportError, ImportProgress, ImportRequest, ProcessStatus,
    SpanFrame,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

fn assert_wire<T>(value: T, expected: Value)
where
    T: Debug + PartialEq + Serialize + DeserializeOwned,
{
    assert_eq!(serde_json::to_value(&value).unwrap(), expected);
    assert_eq!(serde_json::from_value::<T>(expected).unwrap(), value);
}

#[test]
fn import_payloads_match_the_wire_format() {
    let url = "https://youtu.be/0123456789A";
    assert_wire(ImportRequest { url: url.into() }, json!({ "url": url }));

    let opus_url = "/songs/example/example.opus";
    let midi_url = "/songs/example/example.mid";
    assert_wire(
        ImportComplete {
            opus_url: opus_url.into(),
            midi_url: midi_url.into(),
        },
        json!({ "opus_url": opus_url, "midi_url": midi_url }),
    );

    assert_wire(
        ImportProgress::Download { percent: None },
        json!({ "stage": "download", "percent": null }),
    );
    assert_wire(
        ImportProgress::Download {
            percent: Some(25.5),
        },
        json!({ "stage": "download", "percent": 25.5 }),
    );
    assert_wire(
        ImportProgress::Postprocess,
        json!({ "stage": "postprocess" }),
    );
    for (status, wire_status, completed, total) in [
        (ProcessStatus::Started, "started", 0, None),
        (ProcessStatus::Running, "running", 5, Some(10)),
        (ProcessStatus::Finished, "finished", 10, Some(10)),
    ] {
        assert_wire(
            ImportProgress::Process {
                task_id: 1,
                task: "Transcribe".into(),
                completed,
                total,
                status,
            },
            json!({
                "stage": "process",
                "task_id": 1,
                "task": "Transcribe",
                "completed": completed,
                "total": total,
                "status": wire_status,
            }),
        );
    }
}

#[test]
fn http_and_stream_errors_match_their_wire_formats() {
    let report = ErrorReport {
        chain: vec!["Read song metadata".into(), "File missing".into()],
        spantrace: vec![SpanFrame {
            module_path: Some("oscili_web::routes".into()),
            name: "song_file".into(),
            file: None,
            line: None,
            fields: "song=example".into(),
        }],
    };
    let report_json = json!({
        "chain": ["Read song metadata", "File missing"],
        "spantrace": [{
            "module_path": "oscili_web::routes",
            "name": "song_file",
            "file": null,
            "line": null,
            "fields": "song=example",
        }],
    });

    assert_wire(report.clone(), report_json.clone());
    assert_wire(
        ImportError { error: report },
        json!({ "error": report_json }),
    );
}
