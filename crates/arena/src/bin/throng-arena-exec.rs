//! The arena's scenario runner: runs one scenario with this build of throng
//! and writes its outcome (see throng_arena::outcome for the protocol).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let sandbox = throng_arena::sandbox::simulation();
    std::process::exit(throng_arena::exec::main_with_args(&args, sandbox.as_ref()));
}
