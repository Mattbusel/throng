//! Which `run` commands the lead may run without asking (ask mode).
//!
//! A command is safe when every part of it (split on `&&`, `||`, `;`, `|`)
//! starts with a known read-only or build/test command and nothing redirects
//! output or substitutes commands. Everything else asks the user first. The
//! guard still blocks network, push and secrets on top of this.

const SAFE: &[&str] = &[
    // build and test
    "cargo test",
    "cargo check",
    "cargo build",
    "cargo clippy",
    "cargo fmt --check",
    "cargo fmt -- --check",
    "cargo fmt --all -- --check",
    "cargo tree",
    "cargo metadata",
    "cargo doc",
    "cargo bench --no-run",
    "cargo nextest",
    "npm test",
    "npm run test",
    "npm run lint",
    "npm run build",
    "npm run typecheck",
    "npm run check",
    "npx tsc",
    "npx vitest run",
    "npx jest",
    "pnpm test",
    "pnpm run test",
    "pnpm lint",
    "yarn test",
    "yarn lint",
    "bun test",
    "pytest",
    "python -m pytest",
    "python3 -m pytest",
    "py -m pytest",
    "ruff check",
    "mypy",
    "python -m unittest",
    "python3 -m unittest",
    "go test",
    "go build",
    "go vet",
    "gofmt -l",
    "make test",
    "make check",
    "make lint",
    "dotnet test",
    "dotnet build",
    "mvn test",
    "gradle test",
    "./gradlew test",
    // read-only inspection
    "ls",
    "dir",
    "cat",
    "type",
    "head",
    "tail",
    "wc",
    "grep",
    "rg",
    "findstr",
    "tree",
    "pwd",
    "echo",
    "which",
    "where",
    "file",
    "stat",
    "du",
    "sort",
    "uniq",
    "diff",
    "cmp",
    "git status",
    "git diff",
    "git log",
    "git show",
    "git branch",
    "git blame",
    "git ls-files",
    "git rev-parse",
    "git describe",
    "rustc --version",
    "cargo --version",
    "node --version",
    "python --version",
    "go version",
];

fn starts_with_word(cmd: &str, prefix: &str) -> bool {
    cmd == prefix || (cmd.starts_with(prefix) && cmd[prefix.len()..].starts_with(|c: char| c.is_whitespace()))
}

/// Split a command line into its parts at `&&`, `||`, `;` and `|`.
fn parts(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = cmd.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            cur.push(c);
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            ';' => out.push(std::mem::take(&mut cur)),
            '&' | '|' => {
                if chars.peek() == Some(&c) {
                    chars.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

/// True when the command can run without asking.
pub fn is_safe(cmd: &str, extra: &[String]) -> bool {
    let c = cmd.trim();
    if c.is_empty() || c.contains('>') || c.contains('<') || c.contains('`') || c.contains("$(") {
        return false;
    }
    let ps = parts(c);
    !ps.is_empty()
        && ps.iter().all(|p| {
            let lower = p.to_ascii_lowercase();
            // `find` is read-only unless it deletes or execs.
            if starts_with_word(&lower, "find") {
                return !lower.contains("-delete") && !lower.contains("-exec") && !lower.contains("-ok");
            }
            // `git branch` with -d/-D/-m changes refs.
            if starts_with_word(&lower, "git branch") && (lower.contains(" -d") || lower.contains(" -m") || lower.contains("--delete")) {
                return false;
            }
            SAFE.iter().any(|s| starts_with_word(&lower, s)) || extra.iter().any(|s| starts_with_word(&lower, &s.to_ascii_lowercase()))
        })
}

/// The key an "always allow" answer is stored under: the command's first two words.
pub fn always_key(cmd: &str) -> String {
    cmd.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_commands() {
        for c in ["cargo test", "cargo test -p foo -- --nocapture", "git status && git diff", "ls src | grep rs", "pytest -x tests/test_a.py", "find . -name '*.rs'"] {
            assert!(is_safe(c, &[]), "{c}");
        }
        for c in ["rm -rf target", "cargo run", "python script.py", "echo hi > a.txt", "cat $(which x)", "find . -delete", "git branch -D main", "git commit -m x", "cargo testx", "npm install"] {
            assert!(!is_safe(c, &[]), "{c}");
        }
        assert!(is_safe("just test", &["just test".to_string()]));
        assert!(!is_safe("ls; rm a", &[]));
        assert_eq!(always_key("cargo run --release -- x"), "cargo run");
    }
}
