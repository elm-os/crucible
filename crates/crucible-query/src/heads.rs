//! The trace heads that the trace list and live tail read (contract 8.7 and 8.8): the candidates from the store
//! and from the recent index, merged newest first, and the post-operators that resolve each trace's aggregates
//! and drop the hidden heads: a provisional head once its trace has a root, and every root head of a trace but
//! its earliest.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use crucible_plan::{
    Filter, FilterTarget, MAX_LIST, TRACE_LIST_MAX_LIMIT, TraceListRequest, filtered_trace_list,
    trace_root_starts,
};
use crucible_recent::{Consistency, ReadState, RecentSpan};
use crucible_records::{HeadKind, TableId, TimeWindow, Timestamp, TraceId};

use crate::context::QueryServiceError;
use crate::decode::{self, Fields, TraceHeadView};
use crate::facts::TraceFacts;
use crate::service::{Read, Stats, TraceSummary};

/// The default page of the trace list (contract 12.4).
pub const TRACE_LIST_DEFAULT_LIMIT: u32 = 50;

/// The tables the trace list depends on, for the quarantine rule: its heads, their stats and the facts that
/// decorate them.
pub(crate) const LIST_TABLES: [TableId; 5] = [
    TableId::TraceHeads,
    TableId::TraceStats,
    TableId::FactScores,
    TableId::FactTags,
    TableId::FactFlags,
];

/// The tables a trace list under `filter` depends on: [`LIST_TABLES`], and the span table its conditions on
/// spans are evaluated on (`crucible_plan::filtered_trace_list`), whose quarantined pairs can hide traces too.
pub(crate) fn list_tables(filter: &Filter) -> Vec<TableId> {
    let mut tables = LIST_TABLES.to_vec();
    let (_, on_spans) = filter.split(FilterTarget::TraceHeads);
    if !on_spans.is_all() {
        tables.push(if on_spans.unsupported(FilterTarget::SpanCore).is_none() {
            TableId::SpanCore
        } else {
            TableId::SpanPayload
        });
    }
    tables
}

/// One trace of the list.
#[derive(Clone, PartialEq, Debug)]
pub struct TraceListItem {
    /// The head that places the trace in the list.
    pub head: TraceHeadView,
    /// The trace's merged aggregates and resolved picks.
    pub summary: TraceSummary,
    /// Whether the head came from the recent index: the store does not serve it yet.
    pub recent: bool,
    /// The trace's facts: scores without comments, tag edits, flags, and the effective tags (contract 3.8).
    pub facts: TraceFacts,
}

/// A candidate row of the list, from either source.
pub(crate) struct Candidate {
    pub(crate) head: TraceHeadView,
    recent: bool,
}

fn recent_head(span: &RecentSpan) -> Option<Candidate> {
    let s = &span.summary;
    let empty = || Arc::from("");
    Some(Candidate {
        head: TraceHeadView {
            trace_id: s.trace_id,
            span_id: s.span_id,
            head_kind: span.head?,
            start_time: s.start_time,
            end_time: s.end_time,
            name: Arc::clone(&s.name),
            level: s.level,
            status_code: s.status_code,
            user_id: Arc::clone(&s.user_id),
            session_id: Arc::clone(&s.session_id),
            tags: Vec::new(),
            // The head span's own value, which is what its `trace_heads` row will carry.
            environment: Arc::clone(&s.environment),
            release: empty(),
            version: empty(),
            service_name: empty(),
            input_preview: empty(),
            output_preview: empty(),
            lsn: span.lsn,
            received_at: span.received_at,
        },
        recent: true,
    })
}

/// Orders candidates newest first and keeps one per sort tuple: the keyset cursor cannot tell two heads with
/// one tuple apart, so they are one row. A root wins over a provisional head (which the root hides anyway), then
/// the head with the lower span id (the trace page orders a trace's spans by start time, then span id), and then
/// the store's row over the index's.
pub(crate) fn newest_first(mut candidates: Vec<Candidate>) -> Vec<Candidate> {
    candidates.sort_by(|a, b| {
        let rank = |c: &Candidate| (c.head.head_kind != HeadKind::Root, c.head.span_id, c.recent);
        (b.head.key().cmp(&a.head.key())).then(rank(a).cmp(&rank(b)))
    });
    candidates.dedup_by(|later, first| later.head.key() == first.head.key());
    candidates
}

pub(crate) fn page_limit(limit: Option<u32>) -> Result<u32, QueryServiceError> {
    let limit = limit.unwrap_or(TRACE_LIST_DEFAULT_LIMIT);
    if limit == 0 || limit > TRACE_LIST_MAX_LIMIT {
        return Err(QueryServiceError::Validation("limit"));
    }
    Ok(limit)
}

/// What the recent index contributes to one list read.
pub(crate) struct RecentHeads {
    /// The heads to merge, newest first.
    pub(crate) heads: VecDeque<Candidate>,
    pub(crate) state: ReadState,
    /// Whether the index gave the read anything it could use.
    pub(crate) used: bool,
    /// Whether heads the store may not serve yet were left out, because the request has a filter that the
    /// index cannot evaluate (it keeps no tags, release or version, and of the environment only each
    /// span's own value).
    left_out: bool,
}

impl Read<'_> {
    /// Turns the index's entries into the head candidates a list read merges.
    pub(crate) fn recent_heads(
        &self,
        entries: Vec<RecentSpan>,
        state: ReadState,
        filter: &Filter,
        keep: impl Fn(&RecentSpan) -> bool,
    ) -> Result<RecentHeads, QueryServiceError> {
        let entries: Vec<RecentSpan> = self
            .retained(entries)?
            .into_iter()
            .filter(|span| span.head.is_some() && keep(span))
            .collect();
        if !filter.is_all() {
            return Ok(RecentHeads {
                heads: VecDeque::new(),
                state,
                used: false,
                left_out: entries.iter().any(|span| span.lsn > state.watermark),
            });
        }
        let heads = newest_first(entries.iter().filter_map(recent_head).collect());
        Ok(RecentHeads {
            used: !heads.is_empty(),
            heads: heads.into(),
            state,
            left_out: false,
        })
    }

    /// The post-operators of contract 8.2 for one chunk of candidates of a read of `window` as of `as_of`, which
    /// merges the recent index when `merged`: resolves each trace's merged aggregates, drops the hidden heads,
    /// and appends the rest. Among the root heads of a trace only its earliest is shown, the span the trace page
    /// heads the trace with, so a trace whose spans include several without a parent is one row; a provisional
    /// head is shown only while the trace has no root and the head is its earliest (contract 3.9).
    ///
    /// A root that starts with its trace's earliest head (`min_head_start`, over every root and provisional
    /// head) is its trace's earliest root. The earliest root of the other traces with a root candidate is read.
    pub(crate) async fn visible(
        &mut self,
        chunk: Vec<Candidate>,
        window: TimeWindow,
        as_of: Timestamp,
        merged: bool,
        out: &mut Vec<TraceListItem>,
    ) -> Result<(), QueryServiceError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let distinct = |mut ids: Vec<TraceId>| {
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        let ids = distinct(chunk.iter().map(|c| c.head.trace_id).collect());
        let stats = self.stats(&ids).await?;
        let later_roots = chunk.iter().filter(|c| {
            c.head.head_kind == HeadKind::Root
                && stats
                    .get(&c.head.trace_id)
                    .is_none_or(|s| s.min_head_start != c.head.start_time)
        });
        let rooted = distinct(later_roots.map(|c| c.head.trace_id).collect());
        let earliest = self.earliest_roots(&rooted, window, as_of, merged).await?;
        for Candidate { head, recent } in chunk {
            let known = stats.get(&head.trace_id);
            let first_head = known.is_some_and(|s| s.min_head_start == head.start_time);
            // A head whose stats have not landed is shown: nothing says it has a root.
            let stats = known
                .cloned()
                .unwrap_or_else(|| Stats::of_head(head.start_time, head.end_time));
            let shown = match head.head_kind {
                // A root is its trace's earliest when it starts with the trace's earliest head or with the
                // earliest root read; it is shown too when the store did not give the earliest.
                HeadKind::Root => {
                    first_head
                        || earliest
                            .get(&head.trace_id)
                            .is_none_or(|start| head.start_time == *start)
                }
                HeadKind::Provisional => !stats.has_root && head.start_time == stats.min_head_start,
            };
            if shown {
                out.push(TraceListItem {
                    head,
                    summary: stats.resolve(),
                    recent,
                    facts: TraceFacts::default(),
                });
            }
        }
        Ok(())
    }

    /// The start of the earliest root head in `window` of each of `trace_ids`, among the heads that arrived by
    /// `as_of`: from `trace_heads` and, when `merged`, from the recent index. The index is read first, so that an
    /// entry it lets go of before the store read is in the store by then.
    async fn earliest_roots(
        &mut self,
        trace_ids: &[TraceId],
        window: TimeWindow,
        as_of: Timestamp,
        merged: bool,
    ) -> Result<BTreeMap<TraceId, Timestamp>, QueryServiceError> {
        let mut earliest: BTreeMap<TraceId, Timestamp> = BTreeMap::new();
        if trace_ids.is_empty() {
            return Ok(earliest);
        }
        let mut note = |trace_id: TraceId, start: Timestamp| {
            let at = earliest.entry(trace_id).or_insert(start);
            *at = (*at).min(start);
        };
        let (scope, caller) = (self.ctx.scope, self.ctx.caller);
        if merged {
            let (entries, _) = self.service.index.traces(scope, trace_ids);
            for span in self.retained(entries)? {
                let s = &span.summary;
                if span.head == Some(HeadKind::Root)
                    && span.received_at <= as_of
                    && window.contains(s.start_time)
                {
                    note(s.trace_id, s.start_time);
                }
            }
        }
        for ids in trace_ids.chunks(MAX_LIST) {
            let plan = trace_root_starts(scope, window, &self.clamp, caller, ids, as_of);
            for row in self.rows(plan).await? {
                let f = Fields(row.values());
                note(f.trace_id(0)?, f.time(1)?);
            }
        }
        Ok(earliest)
    }

    pub(crate) async fn store_heads(
        &mut self,
        window: TimeWindow,
        request: TraceListRequest,
        filter: &Filter,
    ) -> Result<Vec<Candidate>, QueryServiceError> {
        let plan = filtered_trace_list(
            self.ctx.scope,
            window,
            &self.clamp,
            self.ctx.caller,
            request,
            filter,
        );
        let rows = self.rows(plan).await?;
        rows.iter()
            .map(|row| {
                Ok(Candidate {
                    head: decode::head(row)?,
                    recent: false,
                })
            })
            .collect()
    }
}

pub(crate) fn consistency(base: Consistency, recent: &RecentHeads) -> Consistency {
    if recent.left_out {
        Consistency::Lagging
    } else {
        base
    }
}
