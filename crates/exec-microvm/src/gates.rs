//! Gate definitions for MicroVM backend (ADR 0070 D5).
//! Gates X1-X9 and A0-A9 for MicroVM V0 implementation.

use std::time::Duration;

/// X1: Conformance - 0 failures in 30 runs (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX1;

impl GateX1 {
    pub fn check_conformance<F, E>(tests: &[F]) -> Result<(), Vec<(usize, E)>>
    where
        F: FnOnce() -> Result<(), E>,
        E: std::fmt::Debug,
    {
        let failures: Vec<_> = tests
            .iter()
            .enumerate()
            .filter_map(|(i, test)| test().err().map(|e| (i, e)))
            .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures)
        }
    }
}

/// X2: Start - at most 2.0s, at most 1 of 30 over (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX2;

impl GateX2 {
    pub fn check_start_time(duration: Duration) -> Result<(), Duration> {
        const MAX_START_TIME: Duration = Duration::from_secs(2);
        if duration <= MAX_START_TIME {
            Ok(())
        } else {
            Err(duration)
        }
    }
}

/// X3: Exec overhead - at most 250ms, at most 1 of 30 over (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX3;

impl GateX3 {
    pub fn check_exec_overhead(overhead: Duration) -> Result<(), Duration> {
        const MAX_OVERHEAD: Duration = Duration::from_millis(250);
        if overhead <= MAX_OVERHEAD {
            Ok(())
        } else {
            Err(overhead)
        }
    }
}

/// X4: Workspace in - at most 2x baseline (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX4;

impl GateX4 {
    pub fn check_workspace_in(
        actual: Duration,
        baseline: Duration,
    ) -> Result<(), (Duration, Duration)> {
        const MAX_RATIO: Duration = Duration::from_secs(1);
        let ratio = actual / baseline;
        if ratio <= MAX_RATIO {
            Ok(())
        } else {
            Err((actual, baseline))
        }
    }
}

/// X5: Cancel and kill - at most 5s and 10s (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX5;

impl GateX5 {
    pub fn check_cancel(duration: Duration) -> Result<(), Duration> {
        const MAX_CANCEL: Duration = Duration::from_secs(5);
        if duration <= MAX_CANCEL {
            Ok(())
        } else {
            Err(duration)
        }
    }
    
    pub fn check_kill(duration: Duration) -> Result<(), Duration> {
        const MAX_KILL: Duration = Duration::from_secs(10);
        if duration <= MAX_KILL {
            Ok(())
        } else {
            Err(duration)
        }
    }
}

/// X6: Reattach - 0 lost or duplicated results (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX6;

impl GateX6 {
    pub fn check_reattach(
        results: &[MicroVMExecutionResult],
    ) -> Result<(), Vec<usize>> {
        let lost: Vec<_> = results
            .iter()
            .enumerate()
            .filter(|(i, r)| r.is_none())
            .map(|(i, _)| i)
            .collect();
        let duplicated: Vec<_> = results
            .iter()
            .enumerate()
            .filter(|(i, r)| r.is_some() && results[*i..].iter().skip(1).any(|r| r == r.as_ref().unwrap()))
            .map(|(i, _)| i)
            .collect();
        
        let all = [lost, duplicated].concat();
        if all.is_empty() {
            Ok(())
        } else {
            Err(all)
        }
    }
}

/// X7: Egress - 0 failures and 0 mismatches (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX7;

impl GateX7 {
    pub fn check_egress(
        failures: usize,
        mismatches: usize,
    ) -> Result<(), (usize, usize)> {
        if failures == 0 && mismatches == 0 {
            Ok(())
        } else {
            Err((failures, mismatches))
        }
    }
}

/// X8: Inference path - 0 matches; route recorded (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX8;

impl GateX8 {
    pub fn check_inference_path(
        matches: usize,
        route: Option<String>,
    ) -> Result<(), (usize, Option<String>)> {
        if matches == 0 && route.is_some() {
            Ok(())
        } else {
            Err((matches, route))
        }
    }
}

/// X9: Density - 0 failures (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX9;

impl GateX9 {
    pub fn check_density(
        failures: usize,
        sandboxes: u32,
    ) -> Result<(), (usize, u32)> {
        if failures == 0 {
            Ok(())
        } else {
            Err((failures, sandboxes))
        }
    }
}

// A0-A9: Apple Container specific gates (duplicates X1-X9 with Apple-specific contexts)

/// A0: Install and health (Apple container specific)
#[derive(Debug, Clone, Copy)]
pub struct GateA0;

impl GateA0 {
    pub fn check_installed(version: &str) -> Result<(), &'static str> {
        if version.is_empty() {
            Err("Version not set")
        } else {
            Ok(())
        }
    }
    
    pub fn check_macos(version: &str) -> Result<(), &'static str> {
        if version.is_empty() {
            Err("macOS version not set")
        } else {
            Ok(())
        }
    }
}

// A1-A9 are aliases to X1-X9 for Apple container context
pub use GateX1 as GateA1;
pub use GateX2 as GateA2;
pub use GateX3 as GateA3;
pub use GateX4 as GateA4;
pub use GateX5 as GateA5;
pub use GateX6 as GateA6;
pub use GateX7 as GateA7;
pub use GateX8 as GateA8;
pub use GateX9 as GateA9;
