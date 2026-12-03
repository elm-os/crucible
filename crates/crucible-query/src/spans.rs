//! The spans of one trace, as trace by id and the children of a span read them (contract 8.2 and 8.8): the
//! post-operator that merges the store's spans with the recent index and de-duplicates them by `span_id`, the
//! trace's bounds from `trace_stats`, and the `child_count` of each span.

use std::collections::BTreeMap;

use crucible_plan::{Row, TraceBounds, Value, child_counts, trace_time_bounds};
use crucible_recent::{ReadState, RecentSpan, SpanSummary, WalLocator};
use crucible_records::{
    CostSource, SpanId, TableId, Timestamp, TraceId, TracePublic, Truncation, truncate_str,
};
use crucible_schema::{Column, SpanCoreCol};

use crate::context::QueryServiceError;
use crate::decode::{self, Fields};
use crate::service::{Read, all_time};

/// The tables a read of a trace's spans depends on, for the quarantine rule.
pub(crate) const SPAN_TABLES: [TableId; 2] = [TableId::SpanCore, TableId::TraceStats];

/// The most bytes of a status message a span carries on a read. The store keeps up to 8 KiB, and a trace of
/// 5,000 spans with messages of that size would carry 40 MB.
const STATUS_MESSAGE_READ_BYTES: usize = 1_024;

/// Where a returned span came from.
#[derive(Clone, PartialEq, Debug)]
pub enum SpanSource {
    /// The store: the full `span_core` row, in `SpanCoreCol::ALL` order.
    Store(Row),
    /// The recent index, which holds no previews: the full record is re-read from the WAL at the locator
    /// (`RecentIndex::span_record`).
    Recent(WalLocator),
}

/// One span of a trace.
#[derive(Clone, PartialEq, Debug)]
pub struct TraceSpan {
    /// The list-and-tree view of the span.
    pub summary: SpanSummary,
    /// Where it came from.
    pub source: SpanSource,
    /// The number of direct children, on paged responses.
    pub child_count: Option<u64>,
}

impl TraceSpan {
    pub(crate) fn key(&self) -> (Timestamp, SpanId) {
        (self.summary.start_time, self.summary.span_id)
    }

    /// The span's release. The recent index does not keep it, so a span that only the index holds has none.
    pub fn release(&self) -> Option<&str> {
        self.text(SpanCoreCol::Release)
    }

    /// The `public` flag the span was sent with (`crucible.trace.public` or a mapped library's public flag);
    /// unset when it was sent without one. The recent index does not keep it, so a span that only the index holds
    /// has none.
    pub fn trace_public(&self) -> Option<TracePublic> {
        match self.core_value(SpanCoreCol::TracePublic)? {
            Value::Enum(value) => TracePublic::from_value(*value),
            _ => None,
        }
    }

    /// The span's status message, cut to its first 1,024 bytes at a character boundary; empty when the span set
    /// none. The recent index does not keep it, so a span that only the index holds has none.
    pub fn status_message(&self) -> Option<&str> {
        let message = self.text(SpanCoreCol::StatusMessage)?;
        Some(truncate_str(message, STATUS_MESSAGE_READ_BYTES))
    }

    /// Where the span's cost came from. The recent index does not keep it, so a span that only the index holds
    /// has none.
    pub fn cost_source(&self) -> Option<CostSource> {
        match self.core_value(SpanCoreCol::CostSource)? {
            Value::Enum(value) => CostSource::from_value(*value),
            _ => None,
        }
    }

    /// The model the request named; empty when it named none. The recent index does not keep it, so a span that
    /// only the index holds has none.
    pub fn model_requested(&self) -> Option<&str> {
        self.text(SpanCoreCol::ModelRequested)
    }

    /// The span's provider, as [`TraceSpan::model_requested`] says of the requested model.
    pub fn provider(&self) -> Option<&str> {
        self.text(SpanCoreCol::Provider)
    }

    /// Why the model stopped, in the span's order; empty when it gave no reason. The recent index does not keep
    /// them, so a span that only the index holds has none.
    pub fn finish_reasons(&self) -> Option<Vec<&str>> {
        match self.core_value(SpanCoreCol::FinishReasons)? {
            Value::Array(reasons) => Some(
                reasons
                    .iter()
                    .filter_map(|reason| match reason {
                        Value::String(reason) => Some(reason.as_str()),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => None,
        }
    }

    /// The name of the prompt the span used, as [`TraceSpan::model_requested`] says of the requested model.
    pub fn prompt_name(&self) -> Option<&str> {
        self.text(SpanCoreCol::PromptName)
    }

    /// The version of the prompt the span used, as [`TraceSpan::model_requested`] says of the requested model.
    pub fn prompt_version(&self) -> Option<&str> {
        self.text(SpanCoreCol::PromptVersion)
    }

    /// The span's version, as [`TraceSpan::model_requested`] says of the requested model.
    pub fn version(&self) -> Option<&str> {
        self.text(SpanCoreCol::Version)
    }

    /// The service that sent the span, from its resource's `service.name`; empty when the resource named none.
    /// The recent index does not keep it, so a span that only the index holds has none.
    pub fn service_name(&self) -> Option<&str> {
        self.text(SpanCoreCol::ServiceName)
    }

    /// The version of the service that sent the span, from `service.version`, as
    /// [`TraceSpan::service_name`] says of the service.
    pub fn service_version(&self) -> Option<&str> {
        self.text(SpanCoreCol::ServiceVersion)
    }

    /// When the first output token arrived; none when the span did not say, and for a span that only the
    /// recent index holds, which does not keep it.
    pub fn completion_start_time(&self) -> Option<Timestamp> {
        match self.core_value(SpanCoreCol::CompletionStartTime)? {
            Value::Time(at) => Some(*at),
            _ => None,
        }
    }

    /// Whether the span's input was cut at the size cap, which also names it in the payload's
    /// `truncated_fields` (contract 3.1). The recent index does not keep it, so a span that only the index holds
    /// has none.
    pub fn input_truncated(&self) -> Option<bool> {
        self.cut(SpanCoreCol::InputTruncation)
    }

    /// Whether the span's output was cut at the size cap, as [`TraceSpan::input_truncated`] says of the input.
    pub fn output_truncated(&self) -> Option<bool> {
        self.cut(SpanCoreCol::OutputTruncation)
    }

    /// How long the span lasted, in microseconds: the stored `duration_us`, or for a span that only the recent
    /// index holds, its end minus its start, which is how the store's value is computed.
    pub(crate) fn duration_us(&self) -> u64 {
        match self.core_value(SpanCoreCol::DurationUs) {
            Some(Value::UInt(duration)) => *duration,
            _ => lasted(&self.summary),
        }
    }

    fn cut(&self, column: SpanCoreCol) -> Option<bool> {
        match self.core_value(column)? {
            Value::Enum(value) => Some(*value == Truncation::CapExceeded.value()),
            _ => None,
        }
    }

    fn text(&self, column: SpanCoreCol) -> Option<&str> {
        match self.core_value(column)? {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    /// A column of the span's `span_core` row, for a span the store serves.
    fn core_value(&self, column: SpanCoreCol) -> Option<&Value> {
        let SpanSource::Store(row) = &self.source else {
            return None;
        };
        let at = SpanCoreCol::ALL.iter().position(|c| *c == column)?;
        row.values().get(at)
    }
}

/// How long a span lasted, in microseconds: its end minus its start, and 0 for a span that ended before it
/// started, as `duration_us` is stored.
pub(crate) fn lasted(s: &SpanSummary) -> u64 {
    u64::try_from(s.end_time.micros().saturating_sub(s.start_time.micros())).unwrap_or(0)
}

/// The store's merged `trace_stats` row of a trace.
pub(crate) struct StoredTrace {
    pub(crate) bounds: TraceBounds,
    pub(crate) span_count: u64,
}

pub(crate) fn stored(rows: Vec<Row>) -> Result<Vec<TraceSpan>, QueryServiceError> {
    rows.into_iter()
        .map(|row| {
            let summary = decode::span(&row)?;
            Ok(TraceSpan {
                summary,
                source: SpanSource::Store(row),
                child_count: None,
            })
        })
        .collect()
}

pub(crate) fn recent(span: &RecentSpan) -> TraceSpan {
    TraceSpan {
        summary: span.summary.clone(),
        source: SpanSource::Recent(span.locator),
        child_count: None,
    }
}

/// The post-operator of contract 8.2: merges the store's spans with the recent entries, de-duplicates by
/// `span_id` (the store's row wins, because it is the full row) and orders by `(start_time, span_id)`.
pub(crate) fn merge(
    store: Vec<TraceSpan>,
    recent: impl IntoIterator<Item = TraceSpan>,
) -> Vec<TraceSpan> {
    let mut by_id: BTreeMap<SpanId, TraceSpan> = BTreeMap::new();
    for span in store.into_iter().chain(recent) {
        by_id.entry(span.summary.span_id).or_insert(span);
    }
    let mut spans: Vec<TraceSpan> = by_id.into_values().collect();
    spans.sort_by_key(TraceSpan::key);
    spans
}

pub(crate) fn ids(spans: &[TraceSpan]) -> Vec<SpanId> {
    spans.iter().map(|span| span.summary.span_id).collect()
}

impl Read<'_> {
    pub(crate) async fn stored_trace(
        &mut self,
        trace_id: TraceId,
    ) -> Result<Option<StoredTrace>, QueryServiceError> {
        let (scope, caller) = (self.ctx.scope, self.ctx.caller);
        let plan = trace_time_bounds(scope, all_time()?, &self.clamp, caller, trace_id);
        let Some(row) = self.rows(plan).await?.into_iter().next() else {
            return Ok(None);
        };
        // The outputs: trace_id, min(min_start), max(max_end), sum(span_count), max(has_root), ...
        let f = Fields(row.values());
        Ok(Some(StoredTrace {
            bounds: TraceBounds {
                trace_id,
                min_start: f.time(1)?,
                max_end: f.time(2)?,
            },
            span_count: f.uint(3)?,
        }))
    }

    /// Sets `child_count` on each span: the store's count of its children plus the recent children above the
    /// watermark, which the store's count cannot hold yet.
    pub(crate) async fn count_children(
        &mut self,
        trace: Option<TraceBounds>,
        spans: &mut [TraceSpan],
        recent: &[RecentSpan],
        state: ReadState,
    ) -> Result<(), QueryServiceError> {
        let mut counts: BTreeMap<SpanId, u64> = BTreeMap::new();
        if let (Some(trace), false) = (trace, spans.is_empty()) {
            let (scope, caller) = (self.ctx.scope, self.ctx.caller);
            // One statement holds at most a list of `MAX_LIST` spans.
            for parents in ids(spans).chunks(crucible_plan::MAX_LIST) {
                let plan = child_counts(scope, trace, &self.clamp, caller, parents);
                for row in self.rows(plan).await? {
                    let f = Fields(row.values());
                    counts.insert(f.span_id(0)?, f.uint(1)?);
                }
            }
        }
        for child in recent.iter().filter(|span| span.lsn > state.watermark) {
            *counts.entry(child.summary.parent_span_id).or_default() += 1;
        }
        for span in spans {
            span.child_count = Some(counts.get(&span.summary.span_id).copied().unwrap_or(0));
        }
        Ok(())
    }
}
