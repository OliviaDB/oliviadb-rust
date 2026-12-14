// SPDX-License-Identifier: Apache-2.0
//! `trace::otel_traceparent` (OliviaDB/oliviadb#111): the current OpenTelemetry span context as a
//! W3C `traceparent` (<https://www.w3.org/TR/trace-context/#traceparent-header>; the example ids are
//! the ones of that specification's section 3.2.2).
#![cfg(feature = "opentelemetry")]

use oliviadb::trace::otel_traceparent;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use opentelemetry::Context;

#[test]
fn the_current_span_context_is_the_traceparent() {
    assert_eq!(otel_traceparent(), None, "no span: no header");
    let sc = SpanContext::new(
        TraceId::from_hex("0af7651916cd43dd8448eb211c80319c").unwrap(),
        SpanId::from_hex("b7ad6b7169203331").unwrap(),
        TraceFlags::SAMPLED,
        true,
        TraceState::default(),
    );
    let _g = Context::current().with_remote_span_context(sc).attach();
    assert_eq!(otel_traceparent().as_deref(), Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"));
}
