//! MicroVM execution backend implementation (ADR 0086).
//! Core scaffold with gates X1-X9.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// Stub types for now until omp_core is updated
#[derive(Debug, Clone)]
pub struct ExecutionId(String);

#[derive(Debug, Clone, Copy)]
pub struct ExecutionRequest;

#[derive(Debug, Clone, Copy)]
pub struct ExecutionResponse;

#[derive(Debug, Clone, Copy)]
pub enum ExecutionEvent {}

#[derive(Debug, Clone, Copy)]
pub struct Platform;

#[derive(Debug, Clone, Copy)]
pub struct BuildCommand;

#[derive(Debug, Clone, Copy)]
pub enum Intent {}

#[derive(Debug, Clone, Copy)]
pub struct Requirement;

/// Gate definitions for MicroVM backend (ADR 0070 D5).
/// Gates X1-X9 and A0-A9 for MicroVM V0 implementation.

use std::time::Duration;

/// X1: Conformance - 0 failures in 30 runs (D5)
#[derive(Debug, Clone, Copy)]
pub struct GateX1;

impl GateX1 {
    pub fn check_conformance<F, E>(&self, tests: &[F]) -> Result<(), Vec<(usize, E)>>
    where
        F: Fn() -> Result<(), E>,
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
        if baseline.is_zero() {
            return Err((actual, baseline));
        }
        if actual.as_millis() <= baseline.as_millis().saturating_mul(2) {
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
        results: &[Option<MicroVMExecutionResult>],
    ) -> Result<(), Vec<usize>> {
        let lost: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, result)| result.is_none())
            .map(|(index, _)| index)
            .collect();
        let mut seen = Vec::new();
        let mut duplicated = Vec::new();
        for (index, result) in results.iter().enumerate() {
            let Some(result) = result else { continue };
            if seen.iter().any(|prior| prior == result) {
                duplicated.push(index);
            } else {
                seen.push(result.clone());
            }
        }
        let mut all = lost;
        all.extend(duplicated);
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

/// A0-A9: Apple Container specific gates (duplicates X1-X9 with Apple-specific contexts)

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

/// MicroVM execution request (ADR 0086 core scaffold)
#[derive(Debug, Clone)]
pub struct MicroVMExecutionRequest {
    pub id: ExecutionId,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub intent: Intent,
    pub requirement: Requirement,
    pub target: Platform,
    pub host: Platform,
    /// Gate-specific configuration
    pub gates: MicroVMGates,
}

/// MicroVM execution result
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicroVMExecutionResult {
    Completed { output: String, exit_code: i32 },
    Cancelled { reason: String },
    Killed { reason: String },
    Failed { error: String },
}

/// MicroVM execution handle
#[derive(Debug, Clone)]
pub struct MicroVMHandle {
    pub id: String,
    pub created_at: std::time::Instant,
    pub status: MicroVMStatus,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MicroVMStatus {
    Created,
    Running,
    Stopped,
}

/// MicroVM-specific gate configuration (ADR 0070 D5)
#[derive(Debug, Clone)]
pub struct MicroVMGates {
    pub x1_conformance: bool,
    pub x2_start_time: Option<Duration>,
    pub x3_exec_overhead: Option<Duration>,
    pub x4_workspace_in: Option<Duration>,
    pub x5_cancel: Option<Duration>,
    pub x5_kill: Option<Duration>,
    pub x6_reattach: bool,
    pub x7_egress_failures: usize,
    pub x7_egress_mismatches: usize,
    pub x8_inference_matches: usize,
    pub x8_route: Option<String>,
    pub x9_failures: usize,
}

impl Default for MicroVMGates {
    fn default() -> Self {
        Self {
            x1_conformance: true,
            x2_start_time: Some(Duration::from_secs(2)),
            x3_exec_overhead: Some(Duration::from_millis(250)),
            x4_workspace_in: Some(Duration::from_secs(1)),
            x5_cancel: Some(Duration::from_secs(5)),
            x5_kill: Some(Duration::from_secs(10)),
            x6_reattach: true,
            x7_egress_failures: 0,
            x7_egress_mismatches: 0,
            x8_inference_matches: 0,
            x8_route: None,
            x9_failures: 0,
        }
    }
}

/// MicroVM backend implementation (ADR 0086)
pub struct MicroVMBackend {
    /// Active microVM handles
    handles: Arc<Mutex<HashMap<String, MicroVMHandle>>>,
    /// Gate configuration
    gates: MicroVMGates,
    /// Sandbox adapter. Scaffold unless the operator opts into IsoBox.
    adapter: crate::isobox::SandboxAdapter,
}

impl MicroVMBackend {
    /// Create a new MicroVM backend. Does not launch IsoBox.
    pub fn new() -> Self {
        Self {
            handles: Arc::new(Mutex::new(HashMap::new())),
            gates: MicroVMGates::default(),
            adapter: crate::isobox::SandboxAdapter::Scaffold,
        }
    }

    /// Select the operator-installed IsoBox CLI. A missing binary fails closed.
    pub fn with_isobox(profile: crate::isobox::IsoBoxProfile) -> Self {
        Self {
            handles: Arc::new(Mutex::new(HashMap::new())),
            gates: MicroVMGates::default(),
            adapter: crate::isobox::SandboxAdapter::IsoBox { profile },
        }
    }
    
    /// Create backend with custom gate configuration. Stays on the scaffold.
    pub fn with_gates(gates: MicroVMGates) -> Self {
        Self {
            handles: Arc::new(Mutex::new(HashMap::new())),
            gates,
            adapter: crate::isobox::SandboxAdapter::Scaffold,
        }
    }
    
    /// Execute a command in a MicroVM (ADR 0086 core scaffold)
    pub fn execute(&self, request: MicroVMExecutionRequest) -> Result<MicroVMExecutionResult, String> {
        // Check X1: Conformance - no failures
        if !self.gates.x1_conformance {
            return Err("X1: conformance gate failed".to_string());
        }
        
        // Check X2: Start time
        if let Some(_max_start) = self.gates.x2_start_time {
            // TODO: Measure actual start time
            // For now, assume it passes
        }
        
        // Create MicroVM handle
        let handle = MicroVMHandle {
            id: format!("microvm-{}", request.id.0),
            created_at: std::time::Instant::now(),
            status: MicroVMStatus::Created,
        };
        
        // Store handle
        self.handles.lock().unwrap().insert(handle.id.clone(), handle);
        
        match self.adapter {
            crate::isobox::SandboxAdapter::Scaffold => Ok(MicroVMExecutionResult::Completed {
                output: "MicroVM scaffold; no guest launched".to_string(),
                exit_code: 0,
            }),
            crate::isobox::SandboxAdapter::IsoBox { profile } => {
                let plan = crate::isobox::IsoBoxPlan::new(profile, &request.argv)?;
                let path = std::env::var("PATH").unwrap_or_default();
                let (code, output) = crate::isobox::run(&plan, Some(&path))?;
                Ok(MicroVMExecutionResult::Completed { output, exit_code: code })
            }
        }
    }
    
    /// Cancel a running MicroVM (X5 cancel)
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        let _handle = self.handles.lock().unwrap().get(id)
            .ok_or_else(|| format!("MicroVM {} not found", id))?;
        
        // TODO: Measure cancel time and check X5
        Ok(())
    }
    
    /// Kill a MicroVM (X5 kill)
    pub fn kill(&self, id: &str) -> Result<(), String> {
        let _handle = self.handles.lock().unwrap().get(id)
            .ok_or_else(|| format!("MicroVM {} not found", id))?;
        
        // TODO: Measure kill time and check X5
        Ok(())
    }
    
    /// Reattach to a MicroVM (X6 reattach)
    pub fn reattach(&self, id: &str) -> Result<MicroVMHandle, String> {
        let mut handle = self.handles.lock().unwrap().get(id)
            .ok_or_else(|| format!("MicroVM {} not found", id))?.clone();
        
        handle.status = MicroVMStatus::Running;
        Ok(handle)
    }
    
    /// Get all active handles
    pub fn list_handles(&self) -> Vec<MicroVMHandle> {
        self.handles.lock().unwrap().values().cloned().collect()
    }
}

// Stub ExecutionBackend trait implementation
pub trait ExecutionBackend {
    fn execute(&mut self, request: ExecutionRequest) -> Result<ExecutionResponse, String>;
    fn status(&self, id: &ExecutionId) -> Option<ExecutionResponse>;
}

impl Default for MicroVMBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    #[test]
    fn start_gate_refuses_over_two_seconds() {
        assert!(GateX2::check_start_time(Duration::from_secs(2)).is_ok());
        assert!(GateX2::check_start_time(Duration::from_millis(2001)).is_err());
    }

    #[test]
    fn workspace_gate_uses_two_times_baseline_even_under_one_second() {
        let baseline = Duration::from_millis(400);
        assert!(GateX4::check_workspace_in(Duration::from_millis(800), baseline).is_ok());
        assert!(GateX4::check_workspace_in(Duration::from_millis(801), baseline).is_err());
        assert!(GateX4::check_workspace_in(Duration::from_millis(1), Duration::ZERO).is_err());
    }

    #[test]
    fn reattach_gate_reports_a_lost_or_duplicated_result() {
        let done = MicroVMExecutionResult::Completed { output: "ok".into(), exit_code: 0 };
        assert!(GateX6::check_reattach(&[Some(done.clone())]).is_ok());
        assert_eq!(GateX6::check_reattach(&[None]).unwrap_err(), vec![0]);
        assert_eq!(
            GateX6::check_reattach(&[Some(done.clone()), Some(done)]).unwrap_err(),
            vec![1]
        );
    }
}
