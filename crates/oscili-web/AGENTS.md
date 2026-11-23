# Working on oscili-web

Keep browser-facing JSON request and response types in
[`oscili-web-schema`](../oscili-web-schema). The schema also defines the JSON
payloads for the named SSE events. Keep HTTP handling and server diagnostics here.

## Route errors

Follow the pattern in [src/routes.rs](src/routes.rs) and use the shared
error types in [src/error.rs](src/error.rs).

- Use `color_eyre::eyre::Report` in fallible helpers and background jobs.
  Add operation-specific context with `WrapErr` for results and `ContextCompat`
  for options. Use `eyre!` for failures that originate in the route.
- Return `Result<_, EyreError>` from handlers that send a diagnostic body.
  Choose the HTTP status at the route boundary with `WithStatusCode` and
  propagate the error with `?`. `EyreError` sets the response status and
  serializes the report's `chain` and `spantrace` as JSON.
- Instrument handlers with `#[tracing::instrument]` and skip arguments that
  should be left out of span fields, as `import_youtube` does with `state`.
- After an SSE response has started, log a background job failure with
  `tracing::error!`, convert its report with `error_report`, and send an
  `ImportError` in a terminal `error` event. The report is nested under the
  event data's `error` key. The HTTP status is set when the stream opens.
- Return contextual `EyreError` responses for media lookups that fail with
  `404`, including invalid names, missing files, and missing companions.

```rust
let video_id = youtube::video_id(&request.url)
    .wrap_err("Expected a YouTube video URL")
    .with_status_code(StatusCode::BAD_REQUEST)?;
```
