use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use spatula::operation::OperationProgress;

pub fn directory() -> Option<PathBuf> {
    std::env::var_os("SPATULA_PROGRESS_TRACE_DIR").map(|path| {
        let dir = PathBuf::from(path)
            .canonicalize()
            .expect("SPATULA_PROGRESS_TRACE_DIR must exist");
        assert!(
            dir.is_dir(),
            "SPATULA_PROGRESS_TRACE_DIR must be a directory"
        );
        dir
    })
}

pub struct ProgressTrace {
    path: Option<PathBuf>,
    events: Vec<(Duration, OperationProgress)>,
    end: Option<Duration>,
}

impl ProgressTrace {
    pub fn new(dir: Option<&Path>, kind: &str, number: usize) -> Self {
        let path = dir.map(|dir| {
            let path = dir.join(format!("{kind}-{number}.tsv"));
            assert!(
                !path.try_exists().expect("check trace path"),
                "trace already exists"
            );
            path
        });
        Self {
            path,
            events: Vec::new(),
            end: None,
        }
    }

    pub fn record(&mut self, started: Instant, event: OperationProgress) {
        if self.path.is_some() {
            self.events.push((started.elapsed(), event));
        }
    }

    pub fn finish(&mut self, elapsed: Duration) {
        self.end = Some(elapsed);
    }

    pub fn save(self) -> io::Result<()> {
        let Some(path) = self.path else {
            return Ok(());
        };
        let end = self.end.expect("missing reconcile end");
        let mut out = BufWriter::new(File::create_new(path)?);
        for (elapsed, event) in self.events {
            writeln!(
                out,
                "{}\t{:?}\t{}\t{}",
                elapsed.as_micros(),
                event.stage,
                event.completed,
                event.total.unwrap_or(0)
            )?;
        }
        writeln!(out, "{}\tEnd\t0\t0", end.as_micros())?;
        out.flush()
    }
}
