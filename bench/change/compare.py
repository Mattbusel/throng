#!/usr/bin/env python3
"""Compare whole-word edits in an isolated clone of the Rust 1.90.0 source archive.
No builds, network access, or writes to the input repo. Linux, Python >=3.10.
"""
import argparse, hashlib, json, os, platform, re, statistics, subprocess, tempfile, time
from pathlib import Path

NAMES = dict(TyCtxt="CompilerTypeContext", DefId="DefinitionId",
             LocalDefId="LocalDefinitionId", HirId="HirNodeId",
             DefPathHash="DefinitionPathHash", CrateNum="CrateNumber",
             DefIndex="DefinitionIndex", LocalModDefId="LocalModuleDefinitionId",
             ModDefId="ModuleDefinitionId", TyVid="TypeVariableId",
             ConstVid="ConstantVariableId", ParamEnv="CompilerParamEnv",
             GenericArgsRef="GenericArgumentsRef", ExprKind="CompilerExprKind",
             TyKind="CompilerTypeKind", FnSig="CompilerFunctionSig")

def commands(names):
    # Mappings are fixed above. No interpolated arguments from the command line.
    pattern = r'\b(' + '|'.join(names) + r')\b'
    select = "rg --hidden --no-ignore -g '!.git' -g '*.rs' -l0 '" + pattern + "' ."
    sub = " ".join(r"-e 's/\b" + a + r"\b/" + b + "/g'" for a,b in names.items())
    return {
        "Throng": "throng change --ext rs --apply " + " ".join(a+'='+b for a,b in names.items()),
        "fastmod": " && ".join(r"fastmod --accept-all --hidden -e rs -- '\b"+a+r"\b' "+b+" ." for a,b in names.items()),
        "rg + sd": " && ".join(r"rg --hidden --no-ignore -g '!.git' -g '*.rs' -l0 '\b"+a+r"\b' . | xargs -0 -r sd '\b"+a+r"\b' "+b for a,b in names.items()),
        "rg + sed": select + " | xargs -0 -r -P 8 -n 64 sed -i " + sub,
    }

def git(cwd, *args):
    return subprocess.check_output(['git',*args],cwd=cwd)

def fingerprint(cwd):
    # Compares the complete tracked diff, including modes, path names and blob IDs.
    return hashlib.sha256(git(cwd,'diff','--binary','--full-index','--no-color','--no-ext-diff','--no-textconv','--no-renames','HEAD','--')).hexdigest()

def restore(cwd):
    git(cwd,'restore','--worktree','--','.')
    if git(cwd,'status','--porcelain','-uno'):
        raise RuntimeError("clone did not return to its original state")

def expected(cwd, paths, names):
    rx=re.compile(r'\b(?:'+'|'.join(names)+r')\b')
    changed, count = [],0
    for name in paths:
        p=cwd/name
        if p.is_symlink(): continue
        b=p.read_bytes()
        if not any(k.encode() in b for k in names): continue
        s,n=rx.subn(lambda m:names[m[0]], b.decode('utf-8'))
        if n:
            changed.append(name)
            count+=n
            p.write_bytes(s.encode())
    if not count: raise RuntimeError("No matches. Use a Rust 1.90.0 checkout.")
    digest=fingerprint(cwd)
    restore(cwd)
    return dict(files=len(changed), replacements=count, patch_sha256=digest)

def run(root, rounds):
    files=git(root,'ls-files','-z','*.rs').decode().strip('\0').split('\0')
    if len(files)!=34249: raise ValueError(f"Expected Rust 1.90.0 archive: got {len(files)} Rust files")
    report=dict(source="rust-lang/rust 1.90.0 source archive", rust_paths=len(files),
                tree=git(root,'rev-parse','HEAD^{tree}').decode().strip(), system=platform.platform(),
                cpus=len(os.sched_getaffinity(0)), rounds=rounds, warmups=1,
                method="wall time, warm filesystem, process launch through completed writes; validation and reset excluded",
                versions={cmd:subprocess.check_output([cmd,'--version'],text=True).splitlines()[0]
                          for cmd in ['throng','fastmod','rg','sd','sed','git']}, workloads=[])
    for pairs in [NAMES,dict(list(NAMES.items())[:4]),dict(list(NAMES.items())[:1])]:
        gold=expected(root,files,pairs)
        cmds=commands(pairs)
        case=dict(**gold,names=pairs,commands=cmds,results_ms={k:[] for k in cmds},order=[])
        report['workloads'].append(case)
        keys=list(cmds)
        for i in range(rounds+1):
            labels=keys[i%len(keys):]+keys[:i%len(keys)]
            if i: case['order'].append(labels)
            for name in labels:
                t=time.perf_counter_ns()
                out=subprocess.run(['bash','-euo','pipefail','-c',cmds[name]],cwd=root,stdout=subprocess.PIPE,check=True)
                ms=(time.perf_counter_ns()-t)/1e6
                if name=="Throng" and i==0:
                    case['example']=out.stdout.decode()
                if fingerprint(root)!=gold['patch_sha256'] or git(root,'ls-files','--others','--exclude-standard'):
                    raise RuntimeError(f"{name}: patch mismatch, {len(pairs)} mappings")
                if i: case['results_ms'][name].append(round(ms,3))
                print(len(pairs),i,name,round(ms,1),'ms  verified',flush=True)
                restore(root)
        case['median_ms']={k:round(statistics.median(v),3) for k,v in case['results_ms'].items()}
        print(case['median_ms'],flush=True)
    return report

if __name__=='__main__':
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('source',type=Path)
    ap.add_argument('output',type=Path)
    ap.add_argument('--rounds',type=int,default=8)
    args=ap.parse_args()
    if args.rounds<1: ap.error('rounds must be positive')
    with tempfile.TemporaryDirectory() as temp:
        root=Path(temp)/'rust'
        subprocess.run(['git','clone','-q','--no-hardlinks','--',str(args.source.resolve()),str(root)],check=True)
        report=run(root,args.rounds)
    args.output.write_text(json.dumps(report,indent=2)+'\n')
