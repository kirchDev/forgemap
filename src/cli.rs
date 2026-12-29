use clap::{Arg, ArgAction, Command, value_parser};
use std::{ffi::OsString, path::PathBuf};
fn option(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name).long(name).help(help)
}
fn flag(name: &'static str, help: &'static str) -> Arg {
    option(name, help).action(ArgAction::SetTrue)
}
fn tag_filter() -> Arg {
    option(
        "tag",
        "Restrict to repositories with this exact tag (repeatable)",
    )
    .action(ArgAction::Append)
    .value_parser(crate::tags::parse)
}
fn no_hooks() -> Arg {
    flag(
        "no-hooks",
        "Skip the hooks of your user-level config for new clones",
    )
}
fn agent_sessions() -> Arg {
    let help = "Try to migrate supported Claude Code and Codex session state";
    flag("agents", help).long_help(format!(
        "{help}.\n\
         If ownership is unclear or the checkout has paginated Codex history,\n\
         forgemap warns and leaves that agent's state in place.\n\
         The checkout can still move."
    ))
}
fn t3_help(action: &str) -> String {
    format!(
        "With t3 on PATH and T3 Code running locally, {action}\n\
         Set integrations.t3code to false to disable automatic registration."
    )
}
pub fn command() -> Command {
    Command::new("forgemap")
        .about("Manage a local repository layout")
        .version(env!("FORGEMAP_VERSION"))
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            option("format", "Structured output (json or yaml)")
                .global(true)
                .value_parser(["json", "yaml"]),
        )
        .arg(
            option(
                "color",
                "Color the text for people: auto (default, on a terminal), always or never",
            )
            .global(true)
            .value_name("WHEN")
            .hide_possible_values(true)
            .value_parser(["auto", "always", "never"]),
        )
        .styles(crate::color::HELP)
        .subcommand(worktree())
        .subcommand(backup())
        .subcommand(cd())
        .subcommand(cleanup())
        .subcommand(clone())
        .subcommand(create())
        .subcommand(completion())
        .subcommand(delete())
        .subcommand(exec())
        .subcommand(fork())
        .subcommand(freeze())
        .subcommand(grep().arg(parent()))
        .subcommand(import())
        .subcommand(info())
        .subcommand(list().arg(parent()))
        .subcommand(mcp())
        .subcommand(move_command())
        .subcommand(open())
        .subcommand(path().arg(parent()))
        .subcommand(pick())
        .subcommand(profile())
        .subcommand(restore())
        .subcommand(self_update())
        .subcommand(shell_init())
        .subcommand(stats().arg(parent()))
        .subcommand(status().arg(parent()))
        .subcommand(sync())
        .subcommand(tag())
        .subcommand(unfreeze())
        .subcommand(validate())
        .subcommand(config())
        .subcommand(forge())
}

fn backup() -> Command {
    Command::new("backup")
        .about("Write the list of cloned repositories to a file")
        .arg(
            Arg::new("file")
                .help("JSON file to create or replace")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn restore() -> Command {
    Command::new("restore")
        .about("Clone the repositories from a backup file that are missing in the layout")
        .after_long_help(t3_help(
            "restore can add newly cloned checkouts as projects.",
        ))
        .arg(
            Arg::new("file")
                .help("File written by forgemap backup")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(flag("yes", "Skip the confirmation prompt"))
        .arg(option(
            "concurrency",
            "Number of parallel clones (default: 4)",
        ))
        .arg(flag(
            "sequential",
            "Clone one repo at a time and allow prompts (overrides --concurrency)",
        ))
        .arg(no_hooks())
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

/// Lets the MCP server end a command. Only for commands that change nothing.
fn parent() -> Arg {
    option("parent", "End with this process, which started this one")
        .hide(true)
        .value_parser(value_parser!(u32))
}

fn worktree() -> Command {
    Command::new("worktree")
        .visible_alias("wt")
        .about("Navigate the current repository’s Git worktrees")
        .arg(Arg::new("filter").help("Branch or checkout path"))
        .subcommand(
            Command::new("add")
                .about("Create a checkout for a branch")
                .arg(Arg::new("branch").required(true))
                .arg(option(
                    "base",
                    "Start a new branch at this revision (default HEAD)",
                ))
                .arg(option(
                    "repo",
                    "Use this cloned repository instead of the current one",
                )),
        )
        .subcommand(
            Command::new("remove")
                .about("Remove one linked checkout and keep its branch")
                .arg(
                    Arg::new("target")
                        .help("Branch or path (defaults to the current linked checkout or picker)"),
                )
                .arg(flag("dry-run", "Show the checkout that would be removed"))
                .arg(flag("yes", "Skip the confirmation"))
                .arg(flag(
                    "include-dirty",
                    "Allow removal of uncommitted changes",
                ))
                .arg(flag(
                    "include-unpushed",
                    "Allow removal with unpushed commits",
                ))
                .arg(flag("include-stashed", "Allow removal with stashed work")),
        )
        .arg(
            option("config", "Path to the forgemap config")
                .global(true)
                .value_parser(value_parser!(PathBuf)),
        )
}

fn profile() -> Command {
    Command::new("profile")
        .about("Manage Git identity profiles")
        .subcommand_required(true)
        .arg(
            option("config", "Path to the forgemap config")
                .value_parser(value_parser!(PathBuf))
                .global(true),
        )
        .subcommand(
            Command::new("apply")
                .about("Generate profile rules and propose the global Git include")
                .arg(flag("yes", "Confirm adding the global Git include")),
        )
        .subcommand(
            Command::new("show")
                .about("Show the effective Git identity and its origins")
                .arg(cloned_slug()),
        )
        .subcommand(
            Command::new("set")
                .about("Use a profile for this repository")
                .arg(Arg::new("profile").required(true))
                .arg(cloned_slug()),
        )
        .subcommand(
            Command::new("unset")
                .about("Remove the repository's profile exception")
                .arg(cloned_slug()),
        )
}

fn cloned_slug() -> Arg {
    Arg::new("slug").help("Cloned repository (defaults to the current directory)")
}

fn tag() -> Command {
    let tag = || {
        Arg::new("tag")
            .help("Letters, digits, '-', '_' and '.' (case-sensitive)")
            .required(true)
            .value_parser(crate::tags::parse)
    };
    Command::new("tag")
        .about("Manage the tags of a repository, which --tag selects by")
        .subcommand_required(true)
        .arg(
            option("config", "Path to the forgemap config")
                .value_parser(value_parser!(PathBuf))
                .global(true),
        )
        .subcommand(
            Command::new("add")
                .about("Add a tag to a repository")
                .arg(tag())
                .arg(cloned_slug()),
        )
        .subcommand(
            Command::new("remove")
                .about("Remove a tag from a repository")
                .arg(tag())
                .arg(cloned_slug()),
        )
        .subcommand(
            Command::new("show")
                .about("Show the tags of a repository and whether it is frozen")
                .arg(cloned_slug()),
        )
}

fn freeze() -> Command {
    Command::new("freeze")
        .about("Keep sync --pull, cleanup, move --all and validate --fix away from a repository")
        .arg(cloned_slug())
        .arg(option("config", "Path to the forgemap config").value_parser(value_parser!(PathBuf)))
}

fn unfreeze() -> Command {
    Command::new("unfreeze")
        .about("Let collection commands change a frozen repository again")
        .arg(cloned_slug())
        .arg(option("config", "Path to the forgemap config").value_parser(value_parser!(PathBuf)))
}

fn forge() -> Command {
    Command::new("forge")
        .subcommand_required(true)
        .subcommand(forge_add())
        .subcommand(forge_edit())
        .subcommand(forge_remove())
}

fn forge_remove() -> Command {
    Command::new("remove")
        .about("Remove a forge from the config")
        .arg(Arg::new("key").help("Forge key to remove"))
        .arg(option(
            "default",
            "When removing the default forge, reassign the default to this",
        ))
        .arg(
            option("config", "Path to the forgemap config file to modify")
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(flag("yes", "Skip the confirmation prompt"))
}

fn forge_edit() -> Command {
    Command::new("edit")
        .about("Edit an existing forge (prompts for fields when none are passed)")
        .arg(Arg::new("key").help("Forge key to edit"))
        .arg(option("type", "type"))
        .arg(option("host", "New host"))
        .arg(option("dir", "New directory under root"))
        .arg(option("protocol", "protocol"))
        .arg(
            option("config", "Path to the forgemap config file to modify")
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(flag("yes", "Skip the confirmation prompt"))
}

fn forge_add() -> Command {
    Command::new("add")
        .about("Add a forge to the config (prompts for anything not passed)")
        .arg(Arg::new("key").help("Forge key, e.g. github or work"))
        .arg(option("type", "type"))
        .arg(option("host", "Forge host, e.g. github.com"))
        .arg(option("dir", "Directory under root, e.g. comGithub"))
        .arg(option("protocol", "protocol"))
        .arg(flag("default", "Set this forge as the default"))
        .arg(
            option("config", "Path to the forgemap config file to modify")
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(flag("yes", "Skip the confirmation prompt"))
}

fn config() -> Command {
    Command::new("config")
        .subcommand_required(true)
        .subcommand(config_init())
        .subcommand(config_migrate())
        .subcommand(config_show())
}

fn config_show() -> Command {
    Command::new("show")
        .about("Print the resolved forgemap config and its source path")
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn config_migrate() -> Command {
    Command::new("migrate")
        .about("Show how to migrate a trusted TS or JS config with forgemap v0.14.0")
        .arg(option("config", "Path to the config to migrate").value_parser(value_parser!(PathBuf)))
}

fn config_init() -> Command {
    Command::new("init")
        .about("Create a forgemap.config.yaml in the current (or given) directory")
        .arg(
            option("out", "Directory to write forgemap.config.yaml into")
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(flag(
            "force",
            "Overwrite if forgemap.config.yaml already exists",
        ))
}

fn validate() -> Command {
    Command::new("validate")
        .about("Preflight: check the config schema, required CLI tools, and root directory")
        .arg(flag(
            "fix",
            "Move misplaced checkouts to their local origin's layout path",
        ))
        .arg(agent_sessions().requires("fix"))
        .arg(flag("yes", "Skip confirmation for layout repairs").requires("fix"))
        .arg(flag("json", "Emit a machine-readable JSON report"))
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn sync() -> Command {
    Command::new("sync")
        .about("Run git fetch (or --pull) across every cloned repo, in parallel")
        .after_long_help(t3_help(
            "sync can add every selected main checkout as a project.\n\
             --changed limits only the report. A dry run skips registration.",
        ))
        .arg(flag(
            "dry-run",
            "Show which repositories would be fetched, pulled or skipped",
        ))
        .arg(
            flag(
                "changed",
                "Report only repositories with ref changes or errors",
            )
            .conflicts_with("dry-run"),
        )
        .arg(flag(
            "pull",
            "Pull --ff-only instead of fetch. Skips dirty working trees and mirrors.",
        ))
        .arg(
            flag(
                "no-prune",
                "Keep deleted remote-tracking branches and deleted refs in mirrors",
            )
            .conflicts_with("pull"),
        )
        .arg(
            flag(
                "skip-mirrors",
                "Skip mirrors and other repositories where fetch can change local branches",
            )
            .conflicts_with("pull"),
        )
        .arg(option(
            "concurrency",
            "Number of parallel workers (default: sync.concurrency or 4)",
        ))
        .arg(flag(
            "sequential",
            "Run one repo at a time (overrides --concurrency)",
        ))
        .arg(option("forge", "Restrict to a single forge alias"))
        .arg(option("filter", "filter").action(ArgAction::Append))
        .arg(option("query", "Fuzzy filter against <owner>/<repo>"))
        .arg(tag_filter())
        .arg(flag("cache", "Use the scanned-repos cache"))
        .arg(flag("no-cache", "Disable cache").conflicts_with("cache"))
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn stats() -> Command {
    Command::new("stats")
        .about("Show repository counts and disk usage per forge and namespace, largest first")
        .arg(option("forge", "Restrict to a single forge alias"))
        .arg(
            option(
                "filter",
                "Restrict to an exact owner or forge name (repeatable)",
            )
            .action(ArgAction::Append),
        )
        .arg(option("query", "Fuzzy filter against <owner>/<repo>"))
        .arg(tag_filter())
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn exec() -> Command {
    Command::new("exec")
        .about("Run a program in every cloned repo, without a shell")
        .arg(
            Arg::new("program")
                .help("Program to run in each main checkout, with its arguments")
                .last(true)
                .required(true)
                .num_args(1..)
                .value_parser(value_parser!(OsString)),
        )
        .arg(option("concurrency", "Number of repos to run in at once").default_value("1"))
        .arg(option("forge", "Restrict to a single forge alias"))
        .arg(
            option("filter", "Restrict to an owner or forge (repeatable)")
                .action(ArgAction::Append),
        )
        .arg(option("query", "Fuzzy filter against <owner>/<repo>"))
        .arg(tag_filter())
        .arg(flag("cache", "Use the scanned-repos cache"))
        .arg(flag("no-cache", "Disable cache").conflicts_with("cache"))
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn grep() -> Command {
    Command::new("grep")
        .about("Search the tracked text files of every cloned repo")
        .after_help("Exit codes: 0 for any match, 1 for none, 2 if a search failed")
        .arg(
            Arg::new("pattern")
                .help("Text to find. Put -- before a pattern that starts with a dash")
                .required(true)
                .value_parser(value_parser!(OsString)),
        )
        .arg(flag(
            "regex",
            "Read the pattern as an extended regular expression",
        ))
        .arg(flag("ignore-case", "Match upper and lower case alike"))
        .arg(
            option("max-output", "Stop after this many bytes of matches")
                .hide(true)
                .value_parser(value_parser!(usize)),
        )
        .arg(option("concurrency", "Number of repos to search at once").default_value("16"))
        .arg(option("forge", "Restrict to a single forge alias"))
        .arg(
            option("filter", "Restrict to an owner or forge (repeatable)")
                .action(ArgAction::Append),
        )
        .arg(option("query", "Fuzzy filter against <owner>/<repo>"))
        .arg(tag_filter())
        .arg(flag("cache", "Use the scanned-repos cache"))
        .arg(flag("no-cache", "Disable cache").conflicts_with("cache"))
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn status() -> Command {
    Command::new("status")
        .about("Show checkout status or mirror state, and the last commit per repo")
        .arg(flag("strict", "Exit 1 if any selected repository is dirty"))
        .arg(flag(
            "worktrees",
            "Show every linked worktree below its project",
        ))
        .arg(option(
            "format",
            "Output format: pretty (default), json, or yaml",
        ))
        .arg(option("forge", "Restrict to a single forge alias"))
        .arg(option("filter", "filter").action(ArgAction::Append))
        .arg(option("query", "Fuzzy filter against <owner>/<repo>"))
        .arg(tag_filter())
        .arg(flag("cache", "Use the scanned-repos cache"))
        .arg(flag("no-cache", "Disable cache").conflicts_with("cache"))
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn shell_init() -> Command {
    Command::new("shell-init").about("Print (or --install) a shell wrapper that adds `forgemap cd <slug>` as a real cd. Source it via `eval \"$(forgemap shell-init)\"`.")
.arg(Arg::new("shell").help("shell"))
.arg(option("name","Name of the generated wrapper function (default: forgemap)"))
.arg(flag("aliases","Also define fm for forgemap and fcd for forgemap cd"))
.arg(flag("install","install"))
}

fn self_update() -> Command {
    Command::new("self-update").about("Update forgemap itself — detect which package manager owns this install, show its exact command, and ask before running it")
.arg(flag("check","Only report whether a newer version exists (exit 1 when outdated); never prompt or run"))
.arg(flag("force","Allow installing an older advertised release"))
.arg(flag("print","Print just the update command for this install, without a network request"))
.arg(flag("json","Emit a machine-readable JSON report"))
.arg(flag("yes","Skip the confirmation and run the update command right away"))
}

fn pick() -> Command {
    Command::new("pick")
        .about("Interactively pick a cloned repo from the configured layout and print its path")
        .arg(flag("worktrees", "Include every registered checkout"))
        .arg(Arg::new("query").help("Optional fuzzy filter applied before showing the picker"))
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn path() -> Command {
    Command::new("path").about("Print the local path where a repo lives (or would live)")
.arg(Arg::new("slug").help("owner/repo, forge:owner/repo, full URL, or a fuzzy query matched against cloned repos").required(true))
.arg(flag("cloned","Only resolve to a cloned repo — a slug that is not cloned under its layout path is looked up across forges (used by `cd`)"))
.arg(option("config","Path to the forgemap config (overrides walk-up discovery)").value_parser(value_parser!(PathBuf)))
}

fn open() -> Command {
    Command::new("open").about("Open a repository folder, its forge web page or your editor")
.arg(Arg::new("slug").help("owner/repo, forge:owner/repo, full URL, or a fuzzy query matched against cloned repos (default: current checkout)"))
.arg(flag("editor", "Open the repository in $VISUAL or $EDITOR and wait for it").conflicts_with_all(["web","print"]))
.arg(flag("web", "Open the repository web page in the browser"))
.arg(flag("print", "Print the repository web URL"))
.arg(option("config","Path to the forgemap config (overrides walk-up discovery)").value_parser(value_parser!(PathBuf)))
}

fn move_command() -> Command {
    Command::new("move").about("Move a repo to where its origin points — after a rename, a transfer, or an origin you repointed by hand")
.arg(Arg::new("repo").help("Repo to move: slug, fuzzy query, or explicit checkout path (default: current repo)"))
.arg(flag("all","Move every repo whose folder does not match its origin"))
.arg(flag("remote-check","Ask the forge whether the remote moved, and repoint origin too"))
.arg(flag("no-remote-check","Disable remote-check").conflicts_with("remote-check"))
.arg(agent_sessions())
.arg(flag("dry-run","Only report what would happen; never prompt or move"))
.arg(flag("yes","Skip the confirmation for --all"))
.arg(option("config","Path to the forgemap config (overrides walk-up discovery)").value_parser(value_parser!(PathBuf)))
}

fn list() -> Command {
    Command::new("list").about("List cloned repos; with a query, fuzzy-match by owner/repo and print matches").visible_alias("ls")
.arg(flag("worktrees", "Show every linked worktree below its project"))
.arg(flag("gone", "Check origins and report repositories that are gone or moved"))
        .arg(Arg::new("query").help("Optional search term (matched fuzzily against <owner>/<repo>). Omit to list every repo."))
.arg(option("format","Output format: auto (default), pretty, path, slug, json, or yaml. auto picks pretty in a TTY, path when piped.")
    .value_parser(["auto", "pretty", "path", "slug", "json", "yaml"]))
.arg(option("filter","filter").action(ArgAction::Append))
.arg(tag_filter())
.arg(option("limit","Maximum number of matches to print (default: unlimited)").value_parser(value_parser!(usize)))
.arg(option("config","Path to the forgemap config (overrides walk-up discovery)").value_parser(value_parser!(PathBuf)))
}

fn mcp() -> Command {
    Command::new("mcp")
        .about("Serve forgemap to a program without a shell, over MCP on stdin and stdout")
        .long_about(
            "Serve forgemap to a program without a shell, such as Claude Desktop, over the Model \
             Context Protocol on stdin and stdout. The program starts this command itself. It can \
             list, search, clone, create, fork, fetch and tag repositories and add worktrees. It \
             cannot delete or move repositories, run other commands or change the config. An \
             agent with a shell should use the CLI and the agent skill instead.",
        )
        .after_long_help(t3_help(
            "the clone, create, fork and fetch tools can add projects.\n\
             An unfiltered fetch can register every main checkout.",
        ))
        .arg(
            option(
                "config",
                "Path to the forgemap config (default: the user-level config)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}
fn info() -> Command {
    Command::new("info")
        .about("Describe this installation: version, binary path, node, and resolved config")
        .arg(flag("json", "Emit a machine-readable JSON report"))
        .arg(
            option(
                "config",
                "Path to the forgemap config (overrides walk-up discovery)",
            )
            .value_parser(value_parser!(PathBuf)),
        )
}

fn import() -> Command {
    Command::new("import").about("Adopt an existing repo tree: reconcile folders against git remotes and derive a config")
.after_long_help(t3_help("import can add checkouts as projects,\n\
    even with --no-write-config and --no-remote-check. It uses the paths after any --fix moves."))
.arg(Arg::new("path").help("Directory laid out as <server>/<owner>/<repo>").required(true).value_parser(value_parser!(PathBuf)))
.arg(option("type","Layout type (currently only \"forgemap\")"))
.arg(option("format","Output format: pretty (default), json, or yaml"))
.arg(flag("remote-check","Check each remote for existence/moves (default true)"))
.arg(flag("no-remote-check","Disable remote-check").conflicts_with("remote-check"))
.arg(flag("fix","Apply corrections (move folders, repoint origin URLs)"))
.arg(flag("write-config","Write a YAML config or augment the existing config from the derived structure"))
.arg(flag("no-write-config","Disable write-config").conflicts_with("write-config"))
.arg(option("out","Directory to write the derived config into (defaults to <path>)").value_parser(value_parser!(PathBuf)))
.arg(flag("force","Overwrite an existing config instead of augmenting it"))
}

const T3_REMOVAL: &str = "After deletion, forgemap may also remove a T3 Code project it created.\n\
    T3 cannot detect every change or use. Set integrations.t3code to false to keep projects.";

fn delete() -> Command {
    Command::new("delete").about("Delete one local repo by slug, behind the same safety gates as cleanup (no staleness requirement)")
.after_long_help(T3_REMOVAL)
.arg(Arg::new("slug").help("owner/repo, forge:owner/repo, or full URL").required(true))
.arg(flag("dry-run","Only report what would happen; never prompt or delete"))
.arg(flag("yes","Skip the interactive confirmation (deletes immediately)"))
.arg(flag("include-worktrees","Also remove linked worktrees outside the repo directory"))
.arg(flag("include-dirty","Also delete when there are uncommitted changes (those changes are lost)"))
.arg(flag("include-unpushed","Also delete when there are unpushed commits (those commits are lost)"))
.arg(flag("include-stashed","Also delete when there is stashed work (that stash is lost)"))
.arg(option("config","Path to the forgemap config (overrides walk-up discovery)").value_parser(value_parser!(PathBuf)))
}

fn completion() -> Command {
    Command::new("completion")
        .about("Print a shell completion script. Source via `eval \"$(forgemap completion)\"`.")
        .arg(Arg::new("shell").help("shell"))
        .arg(flag("install", "install"))
}

fn create() -> Command {
    Command::new("create")
        .about("Create a forge repository and clone it into the configured layout")
        .after_long_help(t3_help(
            "create can register the new checkout.\n\
             With --no-clone there is no checkout to register.",
        ))
        .arg(
            Arg::new("slug")
                .help("Repository to create (same forms as clone)")
                .required(true),
        )
        .arg(
            flag("public", "Create a public repository (default private)")
                .conflicts_with("internal"),
        )
        .arg(flag("internal", "Create an internal GitLab project"))
        .arg(option("description", "Set the repository description"))
        .arg(option(
            "template",
            "Template repository, GitLab builtin:<name> or import:<group/project>",
        ))
        .arg(flag("readme", "Initialize with a README").conflicts_with("template"))
        .arg(flag("no-clone", "Create only the remote repository"))
        .arg(no_hooks())
        .arg(option("config", "Path to the forgemap config").value_parser(value_parser!(PathBuf)))
}

fn fork() -> Command {
    Command::new("fork")
        .about(
            "Fork a repository into your namespace and clone the fork into the configured layout",
        )
        .after_long_help(t3_help("forgemap can add your local fork as a project."))
        .arg(
            Arg::new("slug")
                .help("Repository to fork (same forms as clone)")
                .required(true),
        )
        .arg(no_hooks())
        .arg(option("config", "Path to the forgemap config").value_parser(value_parser!(PathBuf)))
}

fn clone() -> Command {
    Command::new("clone").about("Clone one or more repos into the local layout, or discover uncloned repos")
.after_long_help(t3_help("clone can add new and existing checkouts as projects.\n\
    Mirrors and linked worktrees are skipped."))
.arg(Arg::new("slug").help("owner/repo, forge:owner/repo, or full URL — several, space-separated, are cloned in parallel").num_args(1..).conflicts_with_all(["all","forge","namespace","owned","filter","archived","no-forks"]))
.arg(flag("list","List eligible uncloned repositories without cloning").conflicts_with_all(["slug","all","yes","ssh","https","concurrency","sequential","submodules","shallow","partial","no-hooks"]))
.arg(flag("mirror","Clone every ref into a bare mirror").conflicts_with_all(["list","branch","submodules","shallow","partial"]))
.arg(flag("all","Clone all filtered repositories without the picker"))
.arg(flag("yes","Skip confirmation for --all").requires("all"))
.arg(option("forge","Discover repositories on this forge only"))
.arg(option("namespace","Limit discovery to this owner or group path (repeatable)").action(ArgAction::Append))
.arg(flag("owned","Discover only repositories in your personal namespace"))
.arg(option("filter","Fuzzy filter for discovered repositories"))
.arg(flag("archived","Include archived repositories in discovery"))
.arg(flag("no-forks","Omit forks from discovery"))
.arg(option("branch","Check out this branch instead of the default one (exactly one repo)").value_parser(clap::builder::NonEmptyStringValueParser::new()))
.arg(flag("submodules","Also fetch the submodules of every new clone, recursively"))
.arg(flag("shallow","Fetch only the latest commit of one branch, to read the current files"))
.arg(flag("partial","Fetch the full commit history and load file contents on demand, to work in a large repo").conflicts_with("shallow"))
.arg(no_hooks())
.arg(option("concurrency","Number of parallel clones (default: 4)"))
.arg(flag("sequential","Clone one repo at a time and allow prompts (overrides --concurrency)"))
.arg(flag("ssh","Clone every repo over SSH, overriding the configured protocol"))
.arg(flag("https","Clone every repo over HTTPS, overriding the configured protocol").conflicts_with("ssh"))
.arg(option("config","Path to the forgemap config (overrides walk-up discovery)").value_parser(value_parser!(PathBuf)))
}

fn cleanup() -> Command {
    Command::new("cleanup").about("List stale, clean, fully-pushed repos whose remote still exists, then delete them locally after confirmation")
.after_long_help(T3_REMOVAL)
.arg(option("days","Minimum age in days since the last commit (default 365)"))
.arg(option("forge","Restrict to a single forge alias"))
.arg(tag_filter())
.arg(flag("dry-run","Only list candidates; never prompt or delete"))
.arg(flag("yes","Skip the interactive confirmation (deletes immediately)"))
.arg(flag("include-worktrees","Also remove linked worktrees outside the repo directory"))
.arg(flag("include-dirty","Also delete repos with uncommitted changes (those changes are lost)"))
.arg(flag("include-unpushed","Also delete repos with unpushed commits (those commits are lost)"))
.arg(flag("include-stashed","Also delete repos with stashed work (that stash is lost)"))
.arg(flag("cache","Use the scanned-repos cache"))
.arg(flag("no-cache","Disable cache").conflicts_with("cache"))
.arg(option("config","Path to the forgemap config (overrides walk-up discovery)").value_parser(value_parser!(PathBuf)))
}

fn cd() -> Command {
    Command::new("cd")
        .about("Change directory into a repo (requires shell integration)")
        .arg(Arg::new("slug").help("owner/repo, forge:owner/repo, full URL, or fuzzy query"))
}
