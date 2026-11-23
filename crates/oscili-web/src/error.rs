use std::{
    borrow::Cow,
    fmt::{Debug, Display},
    marker::PhantomData,
};

use axum::{Json, body::Body, http::StatusCode, response::IntoResponse};
use color_eyre::eyre::{Report, eyre};
use oscili_web_schema::{ErrorReport, SpanFrame};
use tower_http::catch_panic::ResponseForPanic;

pub trait WithReason<O, E, R> {
    fn with_reason(self, reason: impl Into<Cow<'static, str>>) -> Result<O, Error<E, R>>;
    fn no_additional_reason(self) -> Result<O, Error<E, R>>;
}

#[derive(Debug)]
pub struct Error<E, R> {
    msg: Option<Cow<'static, str>>,
    response: PhantomData<R>,
    pub source: E,
}

impl<E: Display, R: IntoResponse> IntoResponse for Error<E, R>
where
    Error<E, R>: Into<R>,
{
    fn into_response(self) -> axum::response::Response {
        self.into().into_response()
    }
}

impl<O, E, I, R> WithReason<O, I, R> for Result<O, E>
where
    E: Into<I>,
{
    fn with_reason(self, reason: impl Into<Cow<'static, str>>) -> Result<O, Error<I, R>> {
        self.map_err(|e| Error {
            msg: Some(reason.into()),
            response: PhantomData,
            source: e.into(),
        })
    }

    fn no_additional_reason(self) -> Result<O, Error<I, R>> {
        self.map_err(|e| Error {
            msg: None,
            response: PhantomData,
            source: e.into(),
        })
    }
}

impl<E: std::error::Error + 'static, R: Debug> std::error::Error for Error<E, R> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl<E: Display, R> Display for Error<E, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(msg) = &self.msg {
            write!(f, "{}", msg)
        } else {
            self.source.fmt(f)
        }
    }
}

pub(super) fn error_report(error: &Report) -> ErrorReport {
    let chain = error.chain().map(ToString::to_string).collect();
    let mut spantrace = Vec::new();
    if let Some(trace) = error
        .handler()
        .downcast_ref::<color_eyre::Handler>()
        .and_then(color_eyre::Handler::span_trace)
    {
        trace.with_spans(|span, fields| {
            spantrace.push(SpanFrame {
                module_path: span.module_path().map(str::to_owned),
                name: span.name().to_owned(),
                file: span.file().map(str::to_owned),
                line: span.line(),
                fields: fields.to_owned(),
            });
            true
        });
    }
    ErrorReport { chain, spantrace }
}

pub trait AsStatusCode {
    fn status_code(&self) -> StatusCode;
}

impl AsStatusCode for StatusCode {
    fn status_code(&self) -> StatusCode {
        *self
    }
}

#[derive(Debug)]
pub struct EyreError {
    status_code: StatusCode,
    error: Report,
}

impl IntoResponse for EyreError {
    fn into_response(self) -> axum::response::Response {
        (self.status_code, Json(error_report(&self.error))).into_response()
    }
}

impl<E> From<Error<E, EyreError>> for EyreError
where
    E: AsStatusCode,
    E: Send + Sync + std::error::Error + 'static,
{
    fn from(value: Error<E, EyreError>) -> Self {
        let status_code = value.source.status_code();
        let error: Report = value.into();

        Self { status_code, error }
    }
}

#[derive(Clone, Copy)]
pub struct PanicHandler;

impl ResponseForPanic for PanicHandler {
    type ResponseBody = Body;

    fn response_for_panic(
        &mut self,
        err: Box<dyn std::any::Any + Send + 'static>,
    ) -> axum::http::Response<Self::ResponseBody> {
        let error_string = if let Some(s) = err.downcast_ref::<String>() {
            tracing::error!("Service panicked: {}", s);
            s.as_str()
        } else if let Some(s) = err.downcast_ref::<&str>() {
            tracing::error!("Service panicked: {}", s);
            s
        } else {
            let s = "Service panicked but `CatchPanic` was unable to downcast the panic inf
o";
            tracing::error!("{}", s);
            s
        };

        EyreError {
            status_code: StatusCode::INTERNAL_SERVER_ERROR,
            error: eyre!("{}", error_string),
        }
        .into_response()
    }
}

pub trait WithStatusCode<T> {
    fn with_status_code(self, status_code: StatusCode) -> Result<T, EyreError>;
}

impl<T> WithStatusCode<T> for std::result::Result<T, Report> {
    fn with_status_code(self, status_code: StatusCode) -> Result<T, EyreError> {
        self.map_err(|error| EyreError { status_code, error })
    }
}
