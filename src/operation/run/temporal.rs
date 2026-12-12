//! Temporal ruler. Only the scorer sees the end time.
use super::*;
use OperationPhase::*;
use ProgressStage::*;
type Event = (u64, OperationPhase, ProgressStage, u64, u64);

fn read(path: &std::path::Path) -> (Vec<Event>, u64) {
    let mut events = Vec::new();
    for line in std::fs::read_to_string(path).unwrap().lines() {
        let mut cols = line.split('\t');
        let at = cols.next().unwrap().parse().unwrap();
        let stage = match cols.next().unwrap() {
            "End" => return (events, at),
            "Inspect" => Inspect,
            "Download" => Download,
            "Materialize" => Materialize,
            "Verify" => Verify,
            "Commit" => Commit,
            other => panic!("unexpected stage {other}"),
        };
        events.push((
            at,
            ReconcilingInstallation,
            stage,
            cols.next().unwrap().parse().unwrap(),
            cols.next().unwrap().parse().unwrap(),
        ));
    }
    panic!("trace missing End")
}

// Seconds per stage, MB transferred, and percent already staged at download end.
fn synthetic([plan, dl, mat, verify, commit, mb, overlap]: [u64; 7]) -> (Vec<Event>, u64) {
    let mut events = Vec::new();
    let mut at = plan * 1_000_000;
    for (stage, seconds, total, start) in [
        (Download, dl, mb * 1_000_000, 0),
        (Materialize, mat, 6_000_000_000, overlap),
        (Verify, verify, 6_000_000_000, 0),
        (Commit, commit, 6_000_000_000, 0),
    ] {
        if stage == Commit {
            for i in 1..=3 {
                events.push((at, ReconcilingInstallation, Commit, i, 5));
            }
        }
        let n = seconds * 10;
        for i in 0..=n {
            let done = total * (start * n + (100 - start) * i) / (100 * n);
            events.push((
                at + i * 100_000,
                ReconcilingInstallation,
                stage,
                done,
                total,
            ));
        }
        at += seconds * 1_000_000;
    }
    (events, at + 500_000)
}

fn score(request: OperationRequest, (mut events, mut end): (Vec<Event>, u64)) -> (f64, f64, f64) {
    if request == OperationRequest::Run {
        // Model warm prefix and silent auth. No live login or client launch.
        events.push((end, VerifyingInstallation, Inspect, 1, 1));
        events.push((end + 2_000_000, StartingClient, Start, 1, 2));
        end += 18_000_000;
    }
    let mut progress = ProgressAggregator::new(request);
    let mut shown = 0.;
    let mut early = 0;
    let mut errors = Vec::new();
    let mut stream = events.into_iter().peekable();
    for sample in (0..end).step_by(100_000) {
        while let Some((at, phase, stage, done, total)) = stream.next_if(|e| e.0 <= sample) {
            let p = progress.report_at(
                phase,
                stage,
                done,
                (total > 0).then_some(total),
                std::time::Duration::from_micros(at),
            );
            let Some(scale) = p.total else { continue };
            let next = (100.0 * (p.completed as f32 / scale as f32)).round_ties_even() as f64;
            assert!(next >= shown && next <= 100.);
            shown = next;
            if shown == 100. {
                early = early.max(end - at);
            }
        }
        errors.push((shown - 100. * sample as f64 / end as f64).abs());
    }
    errors.sort_by(f64::total_cmp);
    (
        errors.iter().sum::<f64>() / errors.len() as f64,
        errors[errors.len() * 95 / 100],
        early as f64 / 1e6,
    )
}

#[test]
#[ignore = "offline replay: MAE, p95, seconds at 100% before completion"]
fn temporal_ruler() {
    for (label, request, cases) in [
        (
            "clean",
            OperationRequest::Ensure,
            [
                [2, 115, 74, 41, 31, 3200, 0],
                [2, 122, 73, 41, 37, 3200, 0],
                [3, 350, 12, 34, 19, 3200, 85],
                [2, 60, 105, 52, 32, 3200, 25],
                [2, 160, 18, 20, 10, 3200, 65],
            ],
        ),
        (
            "update",
            OperationRequest::Run,
            [
                [23, 62, 74, 40, 34, 1700, 0],
                [19, 49, 71, 36, 33, 1500, 0],
                [31, 8, 19, 20, 20, 267, 20],
                [9, 3, 12, 22, 8, 65, 10],
                [12, 140, 20, 31, 17, 2200, 65],
            ],
        ),
    ] {
        let mut scores = cases.map(|case| {
            let s = score(request, synthetic(case));
            println!("{label} {case:?}: {s:.3?}");
            s.0
        });
        scores.sort_by(f64::total_cmp);
        println!(
            "RULER {label} mean={:.4} median={:.4}",
            scores.iter().sum::<f64>() / 5.,
            scores[2]
        );
        if let Some(dir) = std::env::var_os("SPATULA_PROGRESS_TRACE_DIR") {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&format!("{label}-"))
                    && path.extension().is_some_and(|e| e == "tsv")
                {
                    println!("REPLAY {path:?} {:.3?}", score(request, read(&path)));
                }
            }
        }
    }
}
