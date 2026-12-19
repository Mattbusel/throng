//! What `throng --help` shows: the product sentence, the core commands, and
//! `throng help experimental` for every other command.
//!
//! Only the listing changes. Every subcommand still parses and runs exactly as
//! before; non-core ones are just hidden from `--help`.

use clap::{Command, CommandFactory, FromArgMatches};

/// The product sentence. It is the first line of `throng --help` and of every
/// listing (README, crate descriptions, editor and plugin manifests);
/// scripts/identity-check.mjs keeps them in step.
pub const IDENTITY: &str = "throng is the open-source coding agent that hands back only the changes your tests verified.";

/// The subcommands `throng --help` lists, in this order. A name this build
/// does not have is skipped, so commands that land later (acp, gc, verify)
/// show up once they exist. With clap's own `help` that is at most 12 entries.
/// Every other subcommand is hidden there and listed by `throng help experimental`.
pub const CORE: &[&str] = &["doctor", "run", "check", "verify", "ci", "mcp", "acp", "serve", "app", "models", "gc"];

/// Hidden from `--help` but supported: listed first by `throng help experimental`.
/// Hidden commands not named here are listed as experimental.
const MORE: &[&str] = &["grade", "badge", "sandbox", "stats", "knowledge", "vault", "cache"];

/// The hidden subcommand behind `throng help experimental` (and `throng experimental`).
pub const EXPERIMENTAL: &str = "experimental";

const FOOTER: &str = "More commands, including experiments: throng help experimental\n\
Cloud run history and private repository plans: https://throng.tensorust.com/pricing";

/// The CLI definition as users see it: non-core subcommands hidden, the
/// listing footer, and the hidden `experimental` subcommand.
pub fn command<C: CommandFactory>() -> Command {
    // Core commands in CORE's order (most used first), the rest hidden.
    let cmd = C::command().after_help(FOOTER).mut_subcommands(|s| match CORE.iter().position(|c| s.get_name() == *c) {
        Some(i) => s.display_order(i),
        None => s.hide(true),
    });
    let listing = listing(&cmd);
    cmd.subcommand(Command::new(EXPERIMENTAL).about("List the commands --help does not show").hide(true).override_help(listing))
}

/// Parse the command line like `C::parse()`, with the help layout above.
/// `throng experimental` prints the listing and exits 0.
pub fn parse<C: CommandFactory + FromArgMatches>() -> C {
    try_parse().unwrap_or_else(|e| e.exit())
}

/// Like [`parse`], but hands a parse error back so the caller can report it
/// (for example as a `-p --json` result line) before exiting.
pub fn try_parse<C: CommandFactory + FromArgMatches>() -> Result<C, clap::Error> {
    let mut cmd = command::<C>();
    let mut matches = cmd.try_get_matches_from_mut(std::env::args_os())?;
    if matches.subcommand_name() == Some(EXPERIMENTAL) {
        print!("{}", listing(&cmd));
        std::process::exit(0);
    }
    C::from_arg_matches_mut(&mut matches).map_err(|e| e.format(&mut cmd))
}

/// Every hidden subcommand with the first sentence of its description:
/// supported ones (`MORE`) first, then the experiments.
pub fn listing(cmd: &Command) -> String {
    let hidden: Vec<(&str, String)> =
        cmd.get_subcommands().filter(|s| s.is_hide_set() && s.get_name() != EXPERIMENTAL).map(|s| (s.get_name(), first_sentence(&s.get_about().map(|a| a.to_string()).unwrap_or_default()))).collect();
    let width = hidden.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    let section = |title: &str, rows: Vec<&(&str, String)>| {
        let mut out = format!("{title}\n");
        for (name, about) in rows {
            out.push_str(&format!("  {name:width$}  {about}\n"));
        }
        out
    };
    let (more, experimental): (Vec<_>, Vec<_>) = hidden.iter().partition(|(n, _)| MORE.contains(n));
    let mut out = String::from("Commands that `throng --help` does not list. Each one runs as usual; `throng <command> --help` shows its options.\n\n");
    if !more.is_empty() {
        out.push_str(&section("More commands:", more));
        out.push('\n');
    }
    if !experimental.is_empty() {
        out.push_str(&section("Experimental (research commands; they may change or go away in any release, see docs/research.md):", experimental));
    }
    out
}

/// "Run a swarm. More text." -> "Run a swarm", without the final period, as clap prints abouts.
fn first_sentence(about: &str) -> String {
    let about = about.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = about.find(". ").map_or(about.as_str(), |i| &about[..i]);
    first.trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sentence_keeps_short_abouts_whole() {
        assert_eq!(first_sentence("List the tools throng has forged"), "List the tools throng has forged");
        assert_eq!(first_sentence("Measure model throughput at several\nswarm sizes. More."), "Measure model throughput at several swarm sizes");
        assert_eq!(first_sentence("Obsidian vaults: status, search, read. Configure with `[vault]`."), "Obsidian vaults: status, search, read");
        assert_eq!(first_sentence("Shared result cache for a team."), "Shared result cache for a team");
    }

    #[test]
    fn core_fits_twelve_with_help() {
        assert!(CORE.len() < 12, "CORE plus clap's help must stay within 12");
        assert!(MORE.iter().all(|m| !CORE.contains(m)));
    }
}
