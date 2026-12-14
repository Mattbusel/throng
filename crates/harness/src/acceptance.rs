//! Independent verifier: acceptance tests written by a second model from the
//! goal alone, before any fix exists, and never shown to the workers.
//!
//! Why: on SWE-bench Verified (docs/benchmarks.md) a worker's own proof test
//! let wrong fixes through, because the test and the fix share the same
//! misreading of the issue. A test written blind to the fix, by a different
//! model, does not share it.
//!
//! The flow, in [`crate::swarm::Swarm`]: the verifier runs alongside wave 1 on
//! the untouched repository and may change test files only. Its tests are kept
//! only if they fail on the untouched code (they reproduce the problem). A
//! worker result that passes its own check is then checked again with those
//! tests added; if they fail, the result is rejected and the failure output
//! goes to the next wave of the cost ladder.

use throng_engine::tree::WorkspaceState;

/// The verifier's task: tests only, from the goal alone.
pub fn task(goal: &str) -> String {
    format!(
        "Write acceptance tests for the goal below. Do NOT implement it.\n\n<goal>\n{}\n</goal>\n\n\
Another agent, which you will never see, will make the change later. Your tests decide whether its change is accepted, so they must pass for every correct solution and fail for the current code.\n\n\
Rules:\n\
- Change test files only, and preferably add ONE new test file next to the existing tests of the affected code, named so the project's test runner collects it (Python: `test_<topic>_acceptance.py` in the existing tests folder of that area; Rust: a file under `tests/`). Changes to non-test files are discarded.\n\
- Base every expectation on the goal text and on existing, documented behaviour. Do not assume new function names, parameters, or exact message wording that the goal does not state.\n\
- Cover the exact scenario in the goal and its close variants. Where it fits, add a property or differential check: compare with a simple reference computation, or assert an invariant, over several generated inputs.\n\
- Your tests must fail on the current code because of the problem the goal describes (a wrong value, or the error the goal reports), not because of a mistake in the test (a typo, a wrong import, a missing fixture).\n\
- Keep it small: a handful of focused test functions.\n\
When you are done, reply with a short summary of what the tests check.",
        goal.trim()
    )
}

/// Paths the verifier may contribute: test files and test configuration.
pub fn is_acceptance_path(p: &str) -> bool {
    throng_engine::tamper::is_test_path(p) || p.rsplit('/').next() == Some("conftest.py")
}

/// The test files the verifier changed (everything else is dropped).
pub fn test_files(base: &WorkspaceState, verifier: &WorkspaceState) -> Vec<String> {
    crate::swarm::changed_between(base, verifier).into_iter().filter(|p| is_acceptance_path(p)).collect()
}

/// The base state plus only the verifier's test files.
pub fn overlay(base: &WorkspaceState, verifier: &WorkspaceState, files: &[String]) -> WorkspaceState {
    let mut st = base.clone();
    for p in files {
        st = match verifier.read(p) {
            Ok(b) => st.with_file(p, b),
            Err(_) => st.with_deleted(p),
        };
    }
    st
}

/// A candidate with the acceptance tests merged in (three-way, from `base`).
pub fn apply(candidate: &WorkspaceState, base: &WorkspaceState, acceptance: &WorkspaceState) -> Result<WorkspaceState, String> {
    crate::swarm::merge_into(candidate, base, acceptance)
}

/// What the independent verifier did in one run.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AcceptanceReport {
    /// The verifier model (provider/model).
    pub model: String,
    /// Test files it wrote.
    pub files: Vec<String>,
    /// Its tests that fail on the untouched code (the reproduction).
    pub failing_on_base: Vec<String>,
    /// The tests were used as a gate (they reproduced the problem).
    pub active: bool,
    /// Why the gate is off, when it is.
    pub note: String,
    /// Worker results that passed their own check but failed these tests.
    pub rejected: usize,
    /// Worker results that passed these tests.
    pub accepted: usize,
    pub tokens: u64,
    pub cost_usd: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_test_paths_count() {
        assert!(is_acceptance_path("tests/test_x_acceptance.py"));
        assert!(is_acceptance_path("pkg/tests/conftest.py"));
        assert!(is_acceptance_path("tests/acceptance.rs"));
        assert!(!is_acceptance_path("src/lib.rs"));
        assert!(!is_acceptance_path("django/db/models.py"));
    }

    #[test]
    fn task_keeps_the_goal_and_forbids_fixing() {
        let t = task("make value return 2");
        assert!(t.contains("<goal>\nmake value return 2\n</goal>"));
        assert!(t.contains("Do NOT implement it"));
    }
}
