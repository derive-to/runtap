use std::{future::Future, time::Instant};

use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderMap, Method, StatusCode},
    middleware::Next,
    response::Response,
};
use serde_json::{Value, json};

use super::{
    Activity,
    otlp::{HttpPermit, attribute, nanos},
    retained,
};
use crate::jobs::now_millis;

#[derive(Clone, Copy)]
pub(crate) struct HttpTraceContext {
    pub(super) trace_id: [u8; 16],
    pub(super) span_id: [u8; 8],
    pub(super) export_http: bool,
}

tokio::task_local! {
    static REQUEST_TRACE: Option<HttpTraceContext>;
}

impl HttpTraceContext {
    pub(super) fn current() -> Option<Self> {
        REQUEST_TRACE.try_with(|context| *context).ok().flatten()
    }

    pub(crate) async fn scope<T>(context: Option<Self>, future: impl Future<Output = T>) -> T {
        REQUEST_TRACE.scope(context, future).await
    }

    fn incoming(headers: &HeaderMap) -> Option<(Self, bool)> {
        let all = headers.get_all("traceparent");
        let mut values = all.iter();
        let value = values.next()?.to_str().ok()?;
        if values.next().is_some() || !value.is_ascii() || value.contains(',') {
            return None;
        }
        let mut fields = value.splitn(5, '-');
        let [version] = parse_hex(fields.next()?)?;
        let trace_id = parse_hex(fields.next()?)?;
        let span_id = parse_hex(fields.next()?)?;
        let [flags] = parse_hex(fields.next()?)?;
        if version == 255
            || (version == 0 && fields.next().is_some())
            || trace_id == [0; 16]
            || span_id == [0; 8]
        {
            return None;
        }
        Some((
            Self {
                trace_id,
                span_id,
                export_http: false,
            },
            flags & 1 == 1,
        ))
    }
}

fn parse_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2
        || !value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let mut bytes = [0; N];
    hex::decode_to_slice(value, &mut bytes).ok()?;
    Some(bytes)
}

impl Activity {
    pub(crate) async fn request(&self, mut request: Request, next: Next) -> Response {
        let route = request.extensions().get::<MatchedPath>().cloned();
        let retain = route
            .as_ref()
            .is_some_and(|path| retained::retains(path.as_str()));
        let exporter = self
            .exporter
            .as_ref()
            .filter(|exporter| exporter.http_enabled());
        if !retain && exporter.is_none() {
            return next.run(request).await;
        }
        let mut trace_id = [0; 16];
        let mut span_id = [0; 8];
        let parent = match HttpTraceContext::incoming(request.headers()) {
            Some((_, false)) => return next.run(request).await,
            other => other.map(|(parent, _)| parent),
        };
        let permit = exporter.and_then(|exporter| exporter.reserve_http());
        if getrandom::fill(&mut span_id).is_err() || span_id == [0; 8] {
            return next.run(request).await;
        }
        if let Some(parent) = parent {
            trace_id = parent.trace_id;
        } else if getrandom::fill(&mut trace_id).is_err() || trace_id == [0; 16] {
            return next.run(request).await;
        }
        let context = HttpTraceContext {
            trace_id,
            span_id,
            export_http: permit.is_some(),
        };
        request.extensions_mut().insert(context);
        let mut observation = Observation {
            timer: Instant::now(),
            permit,
            retained: retain.then_some(self),
            span: Some(HttpSpan {
                context,
                parent: parent.map(|parent| parent.span_id),
                method: method(request.method()),
                route,
                status: None,
                start: u64::try_from(now_millis()).unwrap_or_default(),
                end: 0,
            }),
        };
        let response = HttpTraceContext::scope(Some(context), next.run(request)).await;
        if let Some(span) = &mut observation.span {
            span.status = Some(response.status());
        }
        response
    }
}

fn method(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::CONNECT => "CONNECT",
        Method::OPTIONS => "OPTIONS",
        Method::TRACE => "TRACE",
        Method::PATCH => "PATCH",
        _ => "_OTHER",
    }
}

pub(super) struct HttpSpan {
    context: HttpTraceContext,
    parent: Option<[u8; 8]>,
    method: &'static str,
    route: Option<MatchedPath>,
    status: Option<StatusCode>,
    start: u64,
    end: u64,
}

struct Observation<'a> {
    timer: Instant,
    permit: Option<HttpPermit<'a>>,
    retained: Option<&'a Activity>,
    span: Option<HttpSpan>,
}

impl Drop for Observation<'_> {
    fn drop(&mut self) {
        if let Some(mut span) = self.span.take() {
            let elapsed = self.timer.elapsed().as_nanos().div_ceil(1_000_000) as u64;
            span.end = span.start.saturating_add(elapsed);
            if let Some(activity) = self.retained
                && let Some(route) = &span.route
            {
                retained::record(
                    activity,
                    retained::RequestSpan {
                        trace_id: hex::encode(span.context.trace_id),
                        span_id: hex::encode(span.context.span_id),
                        parent_span_id: span.parent.map(hex::encode),
                        method: span.method.into(),
                        route: route.as_str().into(),
                        status: span.status.map(|status| status.as_u16()),
                        started_at: span.start as i64,
                        duration_ms: elapsed as i64,
                    },
                );
            }
            if let Some(permit) = self.permit.take() {
                permit.record(span);
            }
        }
    }
}

impl HttpSpan {
    pub(super) fn value(&self) -> Value {
        let verb = if self.method == "_OTHER" {
            "HTTP"
        } else {
            self.method
        };
        let mut attributes = vec![attribute("http.request.method", self.method)];
        if let Some(status) = self.status {
            attributes.push(json!({"key": "http.response.status_code",
                "value": {"intValue": status.as_u16().to_string()}}));
        }
        let name = match &self.route {
            Some(route) => {
                attributes.push(attribute("http.route", route.as_str()));
                format!("{verb} {}", route.as_str())
            }
            None => verb.to_owned(),
        };
        let mut span = json!({
            "traceId": hex::encode(self.context.trace_id),
            "spanId": hex::encode(self.context.span_id),
            "name": name, "kind": 2,
            "startTimeUnixNano": nanos(self.start), "endTimeUnixNano": nanos(self.end),
            "attributes": attributes,
        });
        if let Some(parent) = self.parent {
            span["parentSpanId"] = json!(hex::encode(parent));
            span["flags"] = json!(0x301);
        }
        if self.status.is_none_or(|status| status.is_server_error()) {
            span["status"] = json!({"code": 2});
        }
        span
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traceparent_validates_fields_and_preserves_the_sampling_decision() {
        let context = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("traceparent", value.parse().unwrap());
            HttpTraceContext::incoming(&headers)
        };
        let (parent, sampled) =
            context("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").unwrap();
        assert_eq!(
            hex::encode(parent.trace_id),
            "4bf92f3577b34da6a3ce929d0e0e4736"
        );
        assert_eq!(hex::encode(parent.span_id), "00f067aa0ba902b7");
        assert!(sampled);
        assert!(
            !context("01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-02-extra")
                .unwrap()
                .1
        );
        for invalid in [
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "00-4BF92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01,00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        ] {
            assert!(context(invalid).is_none());
        }
        let valid = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let mut headers = HeaderMap::new();
        headers.append("traceparent", valid.parse().unwrap());
        headers.append("traceparent", valid.parse().unwrap());
        assert!(HttpTraceContext::incoming(&headers).is_none());
    }
}
