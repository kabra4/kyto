use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConftestPayload {
    pub abs_path: String,
    pub rewritten_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HostCommand {
    Init {
        rootdir: String,
        pythonpath: Vec<String>,
        capture: bool,
        tb_style: String,
        xfail_strict: bool,
        k_expr: Option<String>,
        m_expr: Option<String>,
        lastfailed_only: Option<Vec<String>>,
        failed_first: Option<Vec<String>>,
    },
    CollectModule {
        rel_path: String,
        abs_path: String,
        rewritten_source: Option<String>,
        conftests: Vec<ConftestPayload>,
        allowed_base_nodeids: Vec<String>,
        node_selectors: Vec<String>,
    },
    RunModule {
        rel_path: String,
        abs_path: String,
        rewritten_source: Option<String>,
        conftests: Vec<ConftestPayload>,
        allowed_base_nodeids: Vec<String>,
        node_selectors: Vec<String>,
        skip_nodeids: Vec<String>,
        reruns: usize,
        maxfail_remaining: Option<usize>,
    },
    TeardownSession,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestOutcome {
    Passed,
    Failed,
    Skipped,
    Xfailed,
    Xpassed,
    Error,
}

impl TestOutcome {
    pub fn is_failure(&self) -> bool {
        matches!(self, TestOutcome::Failed | TestOutcome::Error)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResultRecord {
    pub nodeid: String,
    pub outcome: TestOutcome,
    pub duration_ms: f64,
    #[serde(default)]
    pub setup_duration_ms: f64,
    #[serde(default)]
    pub teardown_duration_ms: f64,
    #[serde(default = "default_phase")]
    pub phase: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub longrepr: String,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub reruns: usize,
    #[serde(default)]
    pub reason: Option<String>,
}

fn default_phase() -> String {
    "call".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerEvent {
    Ready {
        python_version: String,
        pytest_version: Option<String>,
        #[serde(default)]
        auth_token: Option<String>,
    },
    Collected {
        rel_path: String,
        nodeids: Vec<String>,
        deselected: usize,
        error: Option<String>,
    },
    TestStart {
        nodeid: String,
    },
    TestResult(TestResultRecord),
    ModuleDone {
        rel_path: String,
        deselected: usize,
        error: Option<String>,
    },
    SessionDone {
        errors: Vec<TestResultRecord>,
    },
}
