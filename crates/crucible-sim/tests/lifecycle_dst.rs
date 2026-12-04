//! The lifecycle simulation suite (contract 13, invariant I9): the retention executor, the mask scheduler, the
//! deletion executor and the node timer of `crucible-lifecycle` over `ChModel` and `PgModel` under crashes,
//! shipper stalls, store faults and lease steals, with the oracle for L1 to L3 and I9 and the nine seeded
//! defects it must catch (docs/testing/lifecycle-simulation.md).
//!
//! Replay one seed:
//!
//! ```sh
//! CRUCIBLE_SIM_SEED=<n> cargo nextest run -p crucible-sim --test lifecycle_dst replay_seed --run-ignored all --no-capture
//! ```

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout
)]
#![allow(clippy::disallowed_methods)]

use std::ops::Range;

use crucible_sim::lifecycle_sim::{Mutant, Options, Outcome, Stats, run_lifecycle_sim};

const REPLAY: &str = "cargo nextest run -p crucible-sim --test lifecycle_dst replay_seed --run-ignored all --no-capture";

fn assert_holds(outcome: &Outcome) {
    assert!(
        outcome.violations.is_empty(),
        "seed {seed} violated: {violations:#?}\n{stats:?}\nreplay: CRUCIBLE_SIM_SEED={seed} {REPLAY}",
        seed = outcome.seed,
        violations = outcome.violations,
        stats = outcome.stats,
    );
}

fn sweep(seeds: Range<u64>, options: Options) -> Stats {
    let mut total = Stats::default();
    for seed in seeds.clone() {
        let outcome = run_lifecycle_sim(seed, options);
        assert_holds(&outcome);
        total.add(&outcome.stats);
    }
    println!("seeds {seeds:?} {options:?}: {total:?}");
    total
}

/// A sweep in which nothing was deleted, dropped, masked or hidden would prove nothing.
fn assert_exercised(total: &Stats) {
    assert!(
        total.frames > 0 && total.shipped > 0 && total.rows_checked > 0,
        "{total:?}"
    );
    assert!(
        total.by_trace > 0 && total.by_user > 0 && total.by_session > 0,
        "{total:?}"
    );
    assert!(
        total.completed > 0
            && total.completed
                == total.by_trace + total.by_user + total.by_session + total.by_project,
        "{total:?}"
    );
    // A project was deleted in every run, frames of it were taken after its deletion, and its control-plane
    // rows were checked. The project that keeps everything wrote late rows into the deleted project's partitions
    // as the deletion acted on them.
    assert!(
        total.by_project > 0 && total.late_frames > 0 && total.control_rows_checked > 0,
        "{total:?}"
    );
    assert!(total.live_late_frames > 0, "{total:?}");
    // The deletion dropped partitions of the project's history, which no project can write to any more, and rows of
    // the project that landed after its request completed were removed within one sweep interval.
    assert!(
        total.history_frames > 0 && total.purge_drops > 0,
        "{total:?}"
    );
    assert!(
        total.after_completion > 0 && total.swept_in_time == total.after_completion,
        "{total:?}"
    );
    assert!(
        total.retention_changes > 0 && total.deletes > 0 && total.drops > 0 && total.masks > 0,
        "{total:?}"
    );
    assert!(total.hidden_reads > 0 && total.stalls > 0, "{total:?}");
    // MCP rows that carry their user where no span of the trace does, by `user_id` or by subject hash.
    assert!(total.mcp_identity_frames > 0, "{total:?}");
    // Deletions by user that name an issuer, and MCP rows they kept because they are hashed under the other.
    assert!(
        total.by_user_issuer > 0 && total.mcp_kept_by_issuer > 0,
        "{total:?}"
    );
}

#[test]
fn retention_and_deletion_are_complete_under_every_fault() {
    let total = sweep(0..24, Options::FAULTY);
    assert_exercised(&total);
    assert!(
        total.crashes > 0 && total.long_downtimes > 0 && total.steals > 0,
        "{total:?}"
    );
    assert!(
        total.failovers > 0 && total.outages > 0 && total.stage_b_drops > 0,
        "{total:?}"
    );
}

#[test]
fn retention_and_deletion_are_complete_without_faults() {
    let total = sweep(1_000..1_010, Options::CALM);
    assert_exercised(&total);
    assert_eq!(total.crashes + total.steals + total.failovers, 0);
}

#[test]
fn five_nodes_share_the_lease_and_every_node_logs_each_request() {
    let options = Options {
        nodes: 5,
        ..Options::FAULTY
    };
    let total = sweep(2_000..2_006, options);
    assert_exercised(&total);
}

/// Seed 400001 under every fault, with the clocks of the even nodes an hour ahead of the database clock and those of
/// the odd nodes an hour behind. No live node's clock is within half the clock margin, so neither a project deletion nor
/// retention may drop a partition, and the late rows of the project that keeps everything, which land as either acts on
/// a partition, stay.
#[test]
fn late_rows_of_a_project_that_keeps_everything_stay_while_clocks_are_an_hour_off() {
    let hour = 3_600_000_000;
    let options = Options {
        skews: Some([hour, -hour]),
        ..Options::FAULTY
    };
    let outcome = run_lifecycle_sim(400_001, options);
    assert_holds(&outcome);
    assert!(outcome.stats.live_late_frames > 0, "{:?}", outcome.stats);
}

/// Seed 200089 without faults: a deletion by session follows a deletion by user that removed the spans of the
/// session's traces in a month in which the session has a `session_rollup` row. The session's deletion must remove
/// that row too, though no span of the month is left to resolve it from.
#[test]
fn a_deletion_by_session_removes_its_rollup_rows_where_a_deletion_by_user_removed_the_spans() {
    let outcome = run_lifecycle_sim(200_089, Options::CALM);
    assert_holds(&outcome);
}

/// The seeds under every fault in which every node was down when the project was to be deleted, for longer than the
/// workload once waited: the project is still deleted, as the API deletes it once a server is up again, and purged.
#[test]
fn a_project_is_deleted_in_every_run_also_when_every_node_is_down_at_first() {
    for seed in [
        100_557, 100_674, 101_430, 101_435, 102_038, 102_275, 102_315,
    ] {
        let outcome = run_lifecycle_sim(seed, Options::FAULTY);
        assert_holds(&outcome);
        assert_eq!(
            outcome.stats.by_project, 1,
            "seed {seed}: {:?}",
            outcome.stats
        );
    }
}

/// The seeds of `seeds` in which the oracle reports a violation that starts with `needle`.
fn catching(seeds: Range<u64>, options: Options, needle: &str) -> Vec<u64> {
    seeds
        .filter(|seed| {
            run_lifecycle_sim(*seed, options)
                .violations
                .iter()
                .any(|violation| violation.starts_with(needle))
        })
        .collect()
}

/// The mutant "skip the checkpoint wait": the deletes are issued while a live node still has frames to ship
/// that were received before the request, so their rows land after the delete and stay.
#[test]
fn skipping_the_checkpoint_wait_is_caught() {
    let options = Options {
        mutant: Some(Mutant::SkipCheckpointWait),
        ..Options::CALM
    };
    let caught = catching(3_000..3_008, options, "I9:");
    println!("skip the checkpoint wait: caught in seeds {caught:?}");
    assert!(!caught.is_empty());
    // A seed that shows the defect holds without it.
    for seed in caught.into_iter().take(2) {
        assert_holds(&run_lifecycle_sim(seed, Options::CALM));
    }
}

/// The mutant "drop the mask cycle": deleted rows stay on disk under their masks and no request is verified.
#[test]
fn dropping_the_mask_cycle_is_caught() {
    let options = Options {
        mutant: Some(Mutant::DropMaskCycle),
        ..Options::CALM
    };
    let masked = catching(4_000..4_003, options, "I9:");
    let stuck = catching(4_000..4_003, options, "L3:");
    println!(
        "drop the mask cycle: rows left in seeds {masked:?}, requests open in seeds {stuck:?}"
    );
    assert_eq!(masked.len(), 3);
    assert_eq!(stuck.len(), 3);
}

/// The mutant "delete without fencing": an action reaches the store with no record of it as issued.
#[test]
fn deleting_without_fencing_is_caught() {
    let options = Options {
        mutant: Some(Mutant::DeleteWithoutFencing),
        ..Options::FAULTY
    };
    let caught = catching(5_000..5_005, options, "L1:");
    println!("delete without fencing: caught in seeds {caught:?}");
    assert_eq!(caught.len(), 5);
}

/// The mutant "MCP rows by trace only": a deletion by user reaches the MCP rows only through the traces that
/// its spans resolve to, and leaves the rows that carry the user, or only the hash of the user's subject, in
/// traces no span of which names the user.
#[test]
fn reaching_mcp_rows_only_by_trace_is_caught() {
    let options = Options {
        mutant: Some(Mutant::McpByTraceOnly),
        ..Options::CALM
    };
    let caught = catching(6_000..6_006, options, "I9:");
    println!("MCP rows by trace only: caught in seeds {caught:?}");
    assert!(!caught.is_empty());
    for seed in caught.into_iter().take(2) {
        assert_holds(&run_lifecycle_sim(seed, Options::CALM));
    }
}

/// The mutant "drop within max_event_age": a project deletion drops a partition that only deleted projects hold rows
/// in without the event-age bound, although the project that keeps everything can still write there, and the late
/// row it writes as the drop is sent goes with the partition.
#[test]
fn dropping_partitions_that_a_live_project_can_still_write_to_is_caught() {
    let options = Options {
        mutant: Some(Mutant::DropWithinEventAge),
        ..Options::CALM
    };
    let caught = catching(8_000..8_006, options, "I9:");
    println!("drop within max_event_age: caught in seeds {caught:?}");
    assert!(!caught.is_empty());
    for seed in caught.into_iter().take(2) {
        assert_holds(&run_lifecycle_sim(seed, Options::CALM));
    }
}

/// The mutant "retention drops within max_event_age": retention drops a partition in which every project with rows has
/// expired without the event-age bound, although the project that keeps everything can still write there, and the
/// late row it writes as retention's drop is sent goes with the partition.
#[test]
fn retention_dropping_partitions_that_a_live_project_can_still_write_to_is_caught() {
    let options = Options {
        mutant: Some(Mutant::RetentionDropWithinEventAge),
        ..Options::CALM
    };
    let caught = catching(9_200..9_206, options, "I9:");
    println!("retention drops within max_event_age: caught in seeds {caught:?}");
    assert!(!caught.is_empty());
    for seed in caught.into_iter().take(2) {
        assert_holds(&run_lifecycle_sim(seed, Options::CALM));
    }
}

/// The mutant "drop shared partitions": a project deletion drops the partitions it reaches although a project
/// that is not deleted holds rows there, and those rows go with it.
#[test]
fn dropping_partitions_that_a_live_project_shares_is_caught() {
    let options = Options {
        mutant: Some(Mutant::DropSharedPartitions),
        ..Options::CALM
    };
    let caught = catching(7_000..7_006, options, "I9:");
    println!("drop shared partitions: caught in seeds {caught:?}");
    assert!(!caught.is_empty());
    for seed in caught.into_iter().take(2) {
        assert_holds(&run_lifecycle_sim(seed, Options::CALM));
    }
}

/// The mutant "sweep disabled": rows of the deleted project that land after its request completed stay.
#[test]
fn disabling_the_purge_sweep_is_caught() {
    let options = Options {
        mutant: Some(Mutant::SweepDisabled),
        ..Options::CALM
    };
    let caught = catching(9_000..9_006, options, "I9");
    println!("sweep disabled: caught in seeds {caught:?}");
    assert!(!caught.is_empty());
    for seed in caught.into_iter().take(2) {
        assert_holds(&run_lifecycle_sim(seed, Options::CALM));
    }
}

/// The mutant "sweep without the project predicate": the sweep removes the late rows it finds by dropping their
/// partition, and the live projects' rows there go with them.
#[test]
fn a_purge_sweep_without_the_project_predicate_is_caught() {
    let options = Options {
        mutant: Some(Mutant::SweepWithoutProject),
        ..Options::CALM
    };
    let caught = catching(9_100..9_106, options, "I9:");
    println!("sweep without the project predicate: caught in seeds {caught:?}");
    assert!(!caught.is_empty());
    for seed in caught.into_iter().take(2) {
        assert_holds(&run_lifecycle_sim(seed, Options::CALM));
    }
}

#[test]
#[ignore = "replays the seed in CRUCIBLE_SIM_SEED"]
fn replay_seed() {
    let seed = std::env::var("CRUCIBLE_SIM_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .expect("set CRUCIBLE_SIM_SEED");
    let outcome = run_lifecycle_sim(seed, Options::FAULTY);
    println!("{outcome:#?}");
    assert_holds(&outcome);
}
