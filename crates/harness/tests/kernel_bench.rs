//! The GPU kernel benchmark under bench/evolve/kernels: the evaluator script runs through the
//! evolve evaluator path and reports "no CUDA GPU" when there is none, and the task subset in
//! tasks.txt is the deterministic, split-marked selection.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use throng_engine::{Engine, EngineConfig};
use throng_harness::evolve::evaluator::Evaluator;

fn kernels_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/evolve/kernels")
}

fn python() -> String {
    std::env::var("THRONG_KERNEL_PY").unwrap_or_else(|_| "python".into())
}

fn task_lines() -> Vec<(String, String)> {
    let text = std::fs::read_to_string(kernels_dir().join("tasks.txt")).unwrap();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut it = l.split_whitespace();
            (it.next().unwrap().to_string(), it.next().expect("split column").to_string())
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_gpu_environment_is_invalid_with_the_no_cuda_gpu_feedback() {
    // The job inherits this process's environment: hide every GPU.
    std::env::set_var("CUDA_VISIBLE_DEVICES", "-1");
    let (rel, _) = task_lines().into_iter().next().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::copy(kernels_dir().join("evaluator.py"), repo.path().join("evaluator.py")).unwrap();
    std::fs::copy(kernels_dir().join("vendor/kernelbench/tasks").join(&rel), repo.path().join("task.py")).unwrap();
    let seed = std::fs::read_to_string(kernels_dir().join("seeds").join(&rel)).unwrap();
    std::fs::write(repo.path().join("cand.py"), &seed).unwrap();

    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let run_dir = repo.path().join(".throng/evolve/kb");
    let cache = repo.path().join(".throng/evolve/cache");
    let cmd = format!("{} evaluator.py --task task.py --candidate cand.py", python());
    let (ev, files) = Evaluator::open(&engine, repo.path(), &run_dir, &cache, &cmd, &["cand.py".to_string()], &[], Duration::from_secs(300)).unwrap();
    let (res, cached) = ev.evaluate(&files, "kernel-bench-test").await.unwrap();
    assert!(!cached);
    assert!(!res.valid, "{res:?}");
    assert_eq!(res.score, 0.0);
    assert!(res.feedback.contains("no CUDA GPU"), "{res:?}");
}

#[test]
fn task_subset_is_the_fixed_20_plus_10_and_deterministic() {
    let tasks = task_lines();
    let l1: Vec<_> = tasks.iter().filter(|(t, _)| t.starts_with("level1/")).collect();
    let l2: Vec<_> = tasks.iter().filter(|(t, _)| t.starts_with("level2/")).collect();
    assert_eq!((l1.len(), l2.len(), tasks.len()), (20, 10, 30));
    let mut names: Vec<_> = tasks.iter().map(|(t, _)| t.clone()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 30, "no duplicates");
    for (t, split) in &tasks {
        assert!(split == "dev" || split == "test", "{t}: {split}");
        assert!(kernels_dir().join("vendor/kernelbench/tasks").join(t).is_file(), "{t} is vendored");
        assert!(kernels_dir().join("seeds").join(t).is_file(), "{t} has a seed");
    }
    assert!(tasks.iter().any(|(_, s)| s == "dev") && tasks.iter().any(|(_, s)| s == "test"));

    // Regenerating from the rule (sha256 ranking with the fixed seed, sha256 parity for the
    // split) reproduces tasks.txt and every seed byte for byte, twice.
    for _ in 0..2 {
        let st = Command::new(python()).arg(kernels_dir().join("select_tasks.py")).arg("--check").status().expect("python is needed");
        assert!(st.success(), "tasks.txt differs from what select_tasks.py generates");
    }
    let out = Command::new(python())
        .arg("-c")
        .arg("import sys,os,hashlib;sys.path.insert(0,sys.argv[1]);import select_tasks as s;from evaluator import make_seed\nfor l in ('level1','level2'):\n  for n in s.select(l):\n    p=os.path.join(sys.argv[1],'seeds',l,n)\n    assert open(p,encoding='utf8').read()==make_seed(open(os.path.join(s.TASKS,l,n),encoding='utf8').read()),p\n    print(l+'/'+n, 'dev' if hashlib.sha256(n.encode()).digest()[-1]%2==0 else 'test')")
        .arg(kernels_dir())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let got: Vec<(String, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| {
            let mut i = l.split_whitespace();
            (i.next().unwrap().to_string(), i.next().unwrap().to_string())
        })
        .collect();
    assert_eq!(got, tasks);
}
