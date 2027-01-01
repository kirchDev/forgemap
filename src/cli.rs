//! The public grammar is shared by dispatch, help and dynamic completion.
use clap::{ArgMatches, Args, Command, CommandFactory, Parser, Subcommand};
use std::{ffi::OsString, path::PathBuf};
use zunder::{App, Globals, Outcome, output::Schema};

#[derive(Parser)]
#[command(name = "forgemap", version = env!("FORGEMAP_VERSION"), about = "Manage a local repository layout", styles = crate::color::HELP, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Operation,
}

fn t3_help(action: &str) -> String {
    format!(
        "With t3 on PATH and T3 Code running locally, {action}\n\
         Set integrations.t3code to false to disable automatic registration."
    )
}

#[derive(Args)]
#[group(skip)]
struct Selection {
    #[arg(long, value_name = "forge", help = "Restrict to a single forge alias")]
    forge: Option<String>,
    #[arg(
        long,
        value_name = "filter",
        help = "Restrict to an owner or forge (repeatable)"
    )]
    filter: Vec<String>,
    #[arg(
        long,
        value_name = "query",
        help = "Fuzzy filter against <owner>/<repo>"
    )]
    query: Option<String>,
    #[arg(
        long,
        value_name = "tag",
        value_parser = crate::tags::parse,
        help = "Restrict to repositories with this exact tag (repeatable)"
    )]
    tag: Vec<String>,
}

#[derive(Args)]
#[group(skip)]
struct Filters {
    #[arg(long, value_name = "forge", help = "Restrict to a single forge alias")]
    forge: Option<String>,
    #[arg(long, value_name = "filter", help = "filter")]
    filter: Vec<String>,
    #[arg(
        long,
        value_name = "query",
        help = "Fuzzy filter against <owner>/<repo>"
    )]
    query: Option<String>,
    #[arg(
        long,
        value_name = "tag",
        value_parser = crate::tags::parse,
        help = "Restrict to repositories with this exact tag (repeatable)"
    )]
    tag: Vec<String>,
}

#[derive(Args)]
#[group(skip)]
struct Cache {
    #[arg(long, help = "Use the scanned-repos cache")]
    cache: bool,
    #[arg(
        id = "no-cache",
        long,
        conflicts_with = "cache",
        help = "Disable cache"
    )]
    no_cache: bool,
}

#[derive(Args)]
#[group(skip)]
struct ConfigPath {
    #[arg(
        long,
        value_name = "config",
        help = "Path to the forgemap config (overrides walk-up discovery)"
    )]
    config: Option<PathBuf>,
}

#[derive(Args)]
#[group(skip)]
struct Cloned {
    #[arg(
        value_name = "slug",
        help = "Cloned repository (defaults to the current directory)"
    )]
    slug: Option<String>,
}

/// Only read-only MCP commands can end with their parent.
#[derive(Args)]
#[group(skip)]
struct Parent {
    #[arg(
        long,
        value_name = "parent",
        hide = true,
        help = "End with this process, which started this one"
    )]
    parent: Option<u32>,
}

#[derive(Args)]
#[group(skip)]
struct Tags {
    #[arg(
        long,
        value_name = "tag",
        value_parser = crate::tags::parse,
        help = "Restrict to repositories with this exact tag (repeatable)"
    )]
    tag: Vec<String>,
}

#[derive(Args)]
#[group(skip)]
struct CloneOptions {
    #[arg(
        long,
        value_name = "concurrency",
        help = "Number of parallel clones (default: 4)"
    )]
    concurrency: Option<String>,
    #[arg(
        long,
        help = "Clone one repo at a time and allow prompts (overrides --concurrency)"
    )]
    sequential: bool,
}

#[derive(Args)]
#[group(skip)]
struct SkipHooks {
    #[arg(
        id = "no-hooks",
        long,
        help = "Skip the hooks of your user-level config for new clones"
    )]
    no_hooks: bool,
}

#[derive(Args)]
#[group(skip)]
struct Deletion {
    #[arg(
        id = "dry-run",
        long,
        help = "Only report what would happen; never prompt or delete"
    )]
    dry_run: bool,
    #[arg(long, help = "Skip the interactive confirmation (deletes immediately)")]
    yes: bool,
    #[arg(
        id = "include-worktrees",
        long,
        help = "Also remove linked worktrees outside the repo directory"
    )]
    include_worktrees: bool,
    #[arg(
        id = "include-dirty",
        long,
        help = "Also delete when there are uncommitted changes (those changes are lost)"
    )]
    include_dirty: bool,
    #[arg(
        id = "include-unpushed",
        long,
        help = "Also delete when there are unpushed commits (those commits are lost)"
    )]
    include_unpushed: bool,
    #[arg(
        id = "include-stashed",
        long,
        help = "Also delete when there is stashed work (that stash is lost)"
    )]
    include_stashed: bool,
}

#[derive(Args)]
#[group(skip)]
struct ForgeFile {
    #[arg(
        long,
        value_name = "config",
        help = "Path to the forgemap config file to modify"
    )]
    config: Option<PathBuf>,
    #[arg(long, help = "Skip the confirmation prompt")]
    yes: bool,
}

#[derive(Args)]
#[group(skip)]
struct ForgeFields {
    #[arg(long, value_name = "type", help = "type")]
    r#type: Option<String>,
    #[arg(long, value_name = "host", help = "New host")]
    host: Option<String>,
    #[arg(long, value_name = "dir", help = "New directory under root")]
    dir: Option<String>,
    #[arg(long, value_name = "protocol", help = "protocol")]
    protocol: Option<String>,
}

#[derive(Subcommand)]
enum Operation {
    #[command(
        about = "Navigate the current repository’s Git worktrees",
        visible_alias = "wt"
    )]
    Worktree {
        #[arg(value_name = "filter", help = "Branch or checkout path")]
        filter: Option<String>,
        #[arg(
            long,
            value_name = "config",
            global = true,
            help = "Path to the forgemap config"
        )]
        config: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<WorktreeCommand>,
    },
    #[command(about = "Write the list of cloned repositories to a file")]
    Backup {
        #[arg(value_name = "file", help = "JSON file to create or replace")]
        file: PathBuf,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(about = "Change directory into a repo (requires shell integration)")]
    Cd {
        #[arg(
            value_name = "slug",
            help = "owner/repo, forge:owner/repo, full URL, or fuzzy query"
        )]
        slug: Option<String>,
    },
    #[command(
        about = "List stale, clean, fully-pushed repos whose remote still exists, then delete them locally after confirmation",
        after_long_help = "After deletion, forgemap may also remove a T3 Code project it created.\nT3 cannot detect every change or use. Set integrations.t3code to false to keep projects."
    )]
    Cleanup {
        #[arg(
            long,
            value_name = "days",
            help = "Minimum age in days since the last commit (default 365)"
        )]
        days: Option<String>,
        #[arg(long, value_name = "forge", help = "Restrict to a single forge alias")]
        forge: Option<String>,
        #[command(flatten)]
        tags: Tags,
        #[arg(
            id = "dry-run",
            long,
            help = "Only list candidates; never prompt or delete"
        )]
        dry_run: bool,
        #[arg(long, help = "Skip the interactive confirmation (deletes immediately)")]
        yes: bool,
        #[arg(
            id = "include-worktrees",
            long,
            help = "Also remove linked worktrees outside the repo directory"
        )]
        include_worktrees: bool,
        #[arg(
            id = "include-dirty",
            long,
            help = "Also delete repos with uncommitted changes (those changes are lost)"
        )]
        include_dirty: bool,
        #[arg(
            id = "include-unpushed",
            long,
            help = "Also delete repos with unpushed commits (those commits are lost)"
        )]
        include_unpushed: bool,
        #[arg(
            id = "include-stashed",
            long,
            help = "Also delete repos with stashed work (that stash is lost)"
        )]
        include_stashed: bool,
        #[command(flatten)]
        cache: Cache,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(
        about = "Clone one or more repos into the local layout, or discover uncloned repos",
        after_long_help = t3_help("clone can add new and existing checkouts as projects.\nMirrors and linked worktrees are skipped.")
    )]
    Clone {
        #[arg(
            value_name = "slug",
            num_args = 1..,
            action = clap::ArgAction::Set,
            conflicts_with_all = ["all", "forge", "namespace", "owned", "filter", "archived", "no-forks"],
            help = "owner/repo, forge:owner/repo, or full URL — several, space-separated, are cloned in parallel"
        )]
        slug: Vec<String>,
        #[arg(
            long,
            conflicts_with_all = ["slug", "all", "yes", "ssh", "https", "concurrency", "sequential", "submodules", "shallow", "partial", "no-hooks"],
            help = "List eligible uncloned repositories without cloning"
        )]
        list: bool,
        #[arg(
            long,
            conflicts_with_all = ["list", "branch", "submodules", "shallow", "partial"],
            help = "Clone every ref into a bare mirror"
        )]
        mirror: bool,
        #[arg(long, help = "Clone all filtered repositories without the picker")]
        all: bool,
        #[arg(long, requires = "all", help = "Skip confirmation for --all")]
        yes: bool,
        #[arg(
            long,
            value_name = "forge",
            help = "Discover repositories on this forge only"
        )]
        forge: Option<String>,
        #[arg(
            long,
            value_name = "namespace",
            help = "Limit discovery to this owner or group path (repeatable)"
        )]
        namespace: Vec<String>,
        #[arg(long, help = "Discover only repositories in your personal namespace")]
        owned: bool,
        #[arg(
            long,
            value_name = "filter",
            help = "Fuzzy filter for discovered repositories"
        )]
        filter: Option<String>,
        #[arg(long, help = "Include archived repositories in discovery")]
        archived: bool,
        #[arg(id = "no-forks", long, help = "Omit forks from discovery")]
        no_forks: bool,
        #[arg(
            long,
            value_name = "branch",
            value_parser = clap::builder::NonEmptyStringValueParser::new(),
            help = "Check out this branch instead of the default one (exactly one repo)"
        )]
        branch: Option<String>,
        #[arg(
            long,
            help = "Also fetch the submodules of every new clone, recursively"
        )]
        submodules: bool,
        #[arg(
            long,
            help = "Fetch only the latest commit of one branch, to read the current files"
        )]
        shallow: bool,
        #[arg(
            long,
            conflicts_with = "shallow",
            help = "Fetch the full commit history and load file contents on demand, to work in a large repo"
        )]
        partial: bool,
        #[command(flatten)]
        skip_hooks: SkipHooks,
        #[command(flatten)]
        clone_options: CloneOptions,
        #[arg(
            long,
            help = "Clone every repo over SSH, overriding the configured protocol"
        )]
        ssh: bool,
        #[arg(
            long,
            conflicts_with = "ssh",
            help = "Clone every repo over HTTPS, overriding the configured protocol"
        )]
        https: bool,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(
        about = "Create a forge repository and clone it into the configured layout",
        after_long_help = t3_help("create can register the new checkout.\nWith --no-clone there is no checkout to register.")
    )]
    Create {
        #[arg(
            value_name = "slug",
            help = "Repository to create (same forms as clone)"
        )]
        slug: String,
        #[arg(
            long,
            conflicts_with = "internal",
            help = "Create a public repository (default private)"
        )]
        public: bool,
        #[arg(long, help = "Create an internal GitLab project")]
        internal: bool,
        #[arg(
            long,
            value_name = "description",
            help = "Set the repository description"
        )]
        description: Option<String>,
        #[arg(
            long,
            value_name = "template",
            help = "Template repository, GitLab builtin:<name> or import:<group/project>"
        )]
        template: Option<String>,
        #[arg(long, conflicts_with = "template", help = "Initialize with a README")]
        readme: bool,
        #[arg(id = "no-clone", long, help = "Create only the remote repository")]
        no_clone: bool,
        #[command(flatten)]
        skip_hooks: SkipHooks,
        #[arg(long, value_name = "config", help = "Path to the forgemap config")]
        config: Option<PathBuf>,
    },
    #[command(
        about = "Print a shell completion script. Source via `eval \"$(forgemap completion)\"`."
    )]
    Completion {
        #[arg(value_name = "shell", help = "shell")]
        shell: Option<String>,
        #[arg(long, help = "install")]
        install: bool,
    },
    #[command(
        about = "Delete one local repo by slug, behind the same safety gates as cleanup (no staleness requirement)",
        after_long_help = "After deletion, forgemap may also remove a T3 Code project it created.\nT3 cannot detect every change or use. Set integrations.t3code to false to keep projects."
    )]
    Delete {
        #[arg(
            value_name = "slug",
            help = "owner/repo, forge:owner/repo, or full URL"
        )]
        slug: String,
        #[command(flatten)]
        deletion: Deletion,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(about = "Run a program in every cloned repo, without a shell")]
    Exec {
        #[arg(
            value_name = "program",
            num_args = 1..,
            action = clap::ArgAction::Set,
            required = true,
            last = true,
            help = "Program to run in each main checkout, with its arguments"
        )]
        program: Vec<OsString>,
        #[arg(
            long,
            value_name = "concurrency",
            default_value = "1",
            help = "Number of repos to run in at once"
        )]
        concurrency: String,
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        cache: Cache,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(
        about = "Fork a repository into your namespace and clone the fork into the configured layout",
        after_long_help = t3_help("forgemap can add your local fork as a project.")
    )]
    Fork {
        #[arg(value_name = "slug", help = "Repository to fork (same forms as clone)")]
        slug: String,
        #[command(flatten)]
        skip_hooks: SkipHooks,
        #[arg(long, value_name = "config", help = "Path to the forgemap config")]
        config: Option<PathBuf>,
    },
    #[command(
        about = "Keep sync --pull, cleanup, move --all and validate --fix away from a repository"
    )]
    Freeze {
        #[command(flatten)]
        cloned: Cloned,
        #[arg(long, value_name = "config", help = "Path to the forgemap config")]
        config: Option<PathBuf>,
    },
    #[command(
        about = "Search the tracked text files of every cloned repo",
        after_help = "Exit codes: 0 for any match, 1 for none, 2 if a search failed"
    )]
    Grep {
        #[arg(
            value_name = "pattern",
            help = "Text to find. Put -- before a pattern that starts with a dash"
        )]
        pattern: OsString,
        #[arg(long, help = "Read the pattern as an extended regular expression")]
        regex: bool,
        #[arg(id = "ignore-case", long, help = "Match upper and lower case alike")]
        ignore_case: bool,
        #[arg(
            id = "max-output",
            long,
            value_name = "max-output",
            hide = true,
            help = "Stop after this many bytes of matches"
        )]
        max_output: Option<usize>,
        #[arg(
            long,
            value_name = "concurrency",
            default_value = "16",
            help = "Number of repos to search at once"
        )]
        concurrency: String,
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        cache: Cache,
        #[command(flatten)]
        config_path: ConfigPath,
        #[command(flatten)]
        parent: Parent,
    },
    #[command(
        about = "Adopt an existing repo tree: reconcile folders against git remotes and derive a config",
        after_long_help = t3_help("import can add checkouts as projects,\neven with --no-write-config and --no-remote-check. It uses the paths after any --fix moves.")
    )]
    #[command(after_help = "Output format: pretty (default), json, or yaml")]
    Import {
        #[arg(long, help = "Use TOML when creating a config")]
        toml: bool,
        #[arg(
            value_name = "path",
            help = "Directory laid out as <server>/<owner>/<repo>"
        )]
        path: PathBuf,
        #[arg(
            long,
            value_name = "type",
            help = "Layout type (currently only \"forgemap\")"
        )]
        r#type: Option<String>,
        #[arg(
            id = "remote-check",
            long,
            help = "Check each remote for existence/moves (default true)"
        )]
        remote_check: bool,
        #[arg(
            id = "no-remote-check",
            long,
            conflicts_with = "remote-check",
            help = "Disable remote-check"
        )]
        no_remote_check: bool,
        #[arg(long, help = "Apply corrections (move folders, repoint origin URLs)")]
        fix: bool,
        #[arg(
            id = "write-config",
            long,
            help = "Write a config or augment the existing config from the derived structure"
        )]
        write_config: bool,
        #[arg(
            id = "no-write-config",
            long,
            conflicts_with = "write-config",
            help = "Disable write-config"
        )]
        no_write_config: bool,
        #[arg(
            long,
            value_name = "out",
            help = "Directory to write the derived config into (defaults to <path>)"
        )]
        out: Option<PathBuf>,
        #[arg(long, help = "Overwrite an existing config instead of augmenting it")]
        force: bool,
    },
    #[command(
        about = "Describe this installation: version, binary path, node, and resolved config"
    )]
    Info {
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(
        about = "List cloned repos; with a query, fuzzy-match by owner/repo and print matches",
        after_help = "Output format: auto (default), pretty, path, slug, json, or yaml. auto picks pretty in a TTY, path when piped.",
        visible_alias = "ls"
    )]
    List {
        #[arg(long, help = "Show every linked worktree below its project")]
        worktrees: bool,
        #[arg(
            long,
            help = "Check origins and report repositories that are gone or moved"
        )]
        gone: bool,
        #[arg(
            value_name = "query",
            help = "Optional search term (matched fuzzily against <owner>/<repo>). Omit to list every repo."
        )]
        query: Option<String>,
        #[arg(long, value_name = "filter", help = "filter")]
        filter: Vec<String>,
        #[command(flatten)]
        tags: Tags,
        #[arg(
            long,
            value_name = "limit",
            help = "Maximum number of matches to print (default: unlimited)"
        )]
        limit: Option<usize>,
        #[command(flatten)]
        config_path: ConfigPath,
        #[command(flatten)]
        parent: Parent,
    },
    #[command(
        about = "Serve forgemap to a program without a shell, over MCP on stdin and stdout",
        long_about = "Serve forgemap to a program without a shell, such as Claude Desktop, over the Model Context Protocol on stdin and stdout. The program starts this command itself. It can list, search, clone, create, fork, fetch and tag repositories and add worktrees. It cannot delete or move repositories, run other commands or change the config. An agent with a shell should use the CLI and the agent skill instead.",
        after_long_help = t3_help("the clone, create, fork and fetch tools can add projects.\nAn unfiltered fetch can register every main checkout.")
    )]
    Mcp {
        #[arg(
            long,
            value_name = "config",
            help = "Path to the forgemap config (default: the user-level config)"
        )]
        config: Option<PathBuf>,
    },
    #[command(
        about = "Move a repo to where its origin points — after a rename, a transfer, or an origin you repointed by hand"
    )]
    Move {
        #[arg(
            value_name = "repo",
            help = "Repo to move: slug, fuzzy query, or explicit checkout path (default: current repo)"
        )]
        repo: Option<String>,
        #[arg(long, help = "Move every repo whose folder does not match its origin")]
        all: bool,
        #[arg(
            id = "remote-check",
            long,
            help = "Ask the forge whether the remote moved, and repoint origin too"
        )]
        remote_check: bool,
        #[arg(
            id = "no-remote-check",
            long,
            conflicts_with = "remote-check",
            help = "Disable remote-check"
        )]
        no_remote_check: bool,
        #[arg(
            long,
            help = "Try to migrate supported Claude Code and Codex session state",
            long_help = "Try to migrate supported Claude Code and Codex session state.\nIf ownership is unclear or the checkout has paginated Codex history,\nforgemap warns and leaves that agent's state in place.\nThe checkout can still move."
        )]
        agents: bool,
        #[arg(
            id = "dry-run",
            long,
            help = "Only report what would happen; never prompt or move"
        )]
        dry_run: bool,
        #[arg(long, help = "Skip the confirmation for --all")]
        yes: bool,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(about = "Open a repository folder, its forge web page or your editor")]
    Open {
        #[arg(
            value_name = "slug",
            help = "owner/repo, forge:owner/repo, full URL, or a fuzzy query matched against cloned repos (default: current checkout)"
        )]
        slug: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["web", "print"],
            help = "Open the repository in $VISUAL or $EDITOR and wait for it"
        )]
        editor: bool,
        #[arg(long, help = "Open the repository web page in the browser")]
        web: bool,
        #[arg(long, help = "Print the repository web URL")]
        print: bool,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(about = "Print the local path where a repo lives (or would live)")]
    Path {
        #[arg(
            value_name = "slug",
            help = "owner/repo, forge:owner/repo, full URL, or a fuzzy query matched against cloned repos"
        )]
        slug: String,
        #[arg(
            long,
            help = "Only resolve to a cloned repo — a slug that is not cloned under its layout path is looked up across forges (used by `cd`)"
        )]
        cloned: bool,
        #[command(flatten)]
        config_path: ConfigPath,
        #[command(flatten)]
        parent: Parent,
    },
    #[command(
        about = "Interactively pick a cloned repo from the configured layout and print its path"
    )]
    Pick {
        #[arg(long, help = "Include every registered checkout")]
        worktrees: bool,
        #[arg(
            value_name = "query",
            help = "Optional fuzzy filter applied before showing the picker"
        )]
        query: Option<String>,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(about = "Manage Git identity profiles", subcommand_required = true)]
    Profile {
        #[arg(
            long,
            value_name = "config",
            global = true,
            help = "Path to the forgemap config"
        )]
        config: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<ProfileCommand>,
    },
    #[command(
        about = "Clone the repositories from a backup file that are missing in the layout",
        after_long_help = t3_help("restore can add newly cloned checkouts as projects.")
    )]
    Restore {
        #[arg(value_name = "file", help = "File written by forgemap backup")]
        file: PathBuf,
        #[arg(long, help = "Skip the confirmation prompt")]
        yes: bool,
        #[command(flatten)]
        clone_options: CloneOptions,
        #[command(flatten)]
        skip_hooks: SkipHooks,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(
        about = "Update forgemap itself — detect which package manager owns this install, show its exact command, and ask before running it"
    )]
    SelfUpdate {
        #[arg(
            long,
            help = "Only report whether a newer version exists (exit 1 when outdated); never prompt or run"
        )]
        check: bool,
        #[arg(long, help = "Allow installing an older advertised release")]
        force: bool,
        #[arg(
            long,
            help = "Print just the update command for this install, without a network request"
        )]
        print: bool,
        #[arg(
            long,
            help = "Skip the confirmation and run the update command right away"
        )]
        yes: bool,
    },
    #[command(
        about = "Print (or --install) a shell wrapper that adds `forgemap cd <slug>` as a real cd. Source it via `eval \"$(forgemap shell-init)\"`."
    )]
    ShellInit {
        #[arg(value_name = "shell", help = "shell")]
        shell: Option<String>,
        #[arg(
            long,
            value_name = "name",
            help = "Name of the generated wrapper function (default: forgemap)"
        )]
        name: Option<String>,
        #[arg(long, help = "Also define fm for forgemap and fcd for forgemap cd")]
        aliases: bool,
        #[arg(long, help = "install")]
        install: bool,
    },
    #[command(
        about = "Show repository counts and disk usage per forge and namespace, largest first"
    )]
    Stats {
        #[arg(long, value_name = "forge", help = "Restrict to a single forge alias")]
        forge: Option<String>,
        #[arg(
            long,
            value_name = "filter",
            help = "Restrict to an exact owner or forge name (repeatable)"
        )]
        filter: Vec<String>,
        #[arg(
            long,
            value_name = "query",
            help = "Fuzzy filter against <owner>/<repo>"
        )]
        query: Option<String>,
        #[command(flatten)]
        tags: Tags,
        #[command(flatten)]
        config_path: ConfigPath,
        #[command(flatten)]
        parent: Parent,
    },
    #[command(about = "Show checkout status or mirror state, and the last commit per repo")]
    #[command(after_help = "Output format: pretty (default), json, or yaml")]
    Status {
        #[arg(long, help = "Exit 1 if any selected repository is dirty")]
        strict: bool,
        #[arg(long, help = "Show every linked worktree below its project")]
        worktrees: bool,
        #[command(flatten)]
        filters: Filters,
        #[command(flatten)]
        cache: Cache,
        #[command(flatten)]
        config_path: ConfigPath,
        #[command(flatten)]
        parent: Parent,
    },
    #[command(
        about = "Run git fetch (or --pull) across every cloned repo, in parallel",
        after_long_help = t3_help("sync can add every selected main checkout as a project.\n--changed limits only the report. A dry run skips registration.")
    )]
    Sync {
        #[arg(
            id = "dry-run",
            long,
            help = "Show which repositories would be fetched, pulled or skipped"
        )]
        dry_run: bool,
        #[arg(
            long,
            conflicts_with = "dry-run",
            help = "Report only repositories with ref changes or errors"
        )]
        changed: bool,
        #[arg(
            long,
            help = "Pull --ff-only instead of fetch. Skips dirty working trees and mirrors."
        )]
        pull: bool,
        #[arg(
            id = "no-prune",
            long,
            conflicts_with = "pull",
            help = "Keep deleted remote-tracking branches and deleted refs in mirrors"
        )]
        no_prune: bool,
        #[arg(
            id = "skip-mirrors",
            long,
            conflicts_with = "pull",
            help = "Skip mirrors and other repositories where fetch can change local branches"
        )]
        skip_mirrors: bool,
        #[arg(
            long,
            value_name = "concurrency",
            help = "Number of parallel workers (default: sync.concurrency or 4)"
        )]
        concurrency: Option<String>,
        #[arg(long, help = "Run one repo at a time (overrides --concurrency)")]
        sequential: bool,
        #[command(flatten)]
        filters: Filters,
        #[command(flatten)]
        cache: Cache,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(
        about = "Manage the tags of a repository, which --tag selects by",
        subcommand_required = true
    )]
    Tag {
        #[arg(
            long,
            value_name = "config",
            global = true,
            help = "Path to the forgemap config"
        )]
        config: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<TagCommand>,
    },
    #[command(about = "Let collection commands change a frozen repository again")]
    Unfreeze {
        #[command(flatten)]
        cloned: Cloned,
        #[arg(long, value_name = "config", help = "Path to the forgemap config")]
        config: Option<PathBuf>,
    },
    #[command(about = "Preflight: check the config schema, required CLI tools, and root directory")]
    Validate {
        #[arg(
            long,
            help = "Move misplaced checkouts to their local origin's layout path"
        )]
        fix: bool,
        #[arg(
            long,
            requires = "fix",
            help = "Try to migrate supported Claude Code and Codex session state",
            long_help = "Try to migrate supported Claude Code and Codex session state.\nIf ownership is unclear or the checkout has paginated Codex history,\nforgemap warns and leaves that agent's state in place.\nThe checkout can still move."
        )]
        agents: bool,
        #[arg(long, requires = "fix", help = "Skip confirmation for layout repairs")]
        yes: bool,
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(subcommand_required = true)]
    Config {
        #[command(subcommand)]
        action: Option<ConfigCommand>,
    },
    #[command(subcommand_required = true)]
    Forge {
        #[command(subcommand)]
        action: Option<ForgeCommand>,
    },
}

#[derive(Subcommand)]
enum WorktreeCommand {
    #[command(about = "Create a checkout for a branch")]
    Add {
        #[arg(value_name = "branch")]
        branch: String,
        #[arg(
            long,
            value_name = "base",
            help = "Start a new branch at this revision (default HEAD)"
        )]
        base: Option<String>,
        #[arg(
            long,
            value_name = "repo",
            help = "Use this cloned repository instead of the current one"
        )]
        repo: Option<String>,
    },
    #[command(about = "Remove one linked checkout and keep its branch")]
    Remove {
        #[arg(
            value_name = "target",
            help = "Branch or path (defaults to the current linked checkout or picker)"
        )]
        target: Option<String>,
        #[arg(id = "dry-run", long, help = "Show the checkout that would be removed")]
        dry_run: bool,
        #[arg(long, help = "Skip the confirmation")]
        yes: bool,
        #[arg(
            id = "include-dirty",
            long,
            help = "Allow removal of uncommitted changes"
        )]
        include_dirty: bool,
        #[arg(
            id = "include-unpushed",
            long,
            help = "Allow removal with unpushed commits"
        )]
        include_unpushed: bool,
        #[arg(id = "include-stashed", long, help = "Allow removal with stashed work")]
        include_stashed: bool,
    },
}

#[derive(Subcommand)]
enum ProfileCommand {
    #[command(about = "Generate profile rules and propose the global Git include")]
    Apply {
        #[arg(long, help = "Confirm adding the global Git include")]
        yes: bool,
    },
    #[command(about = "Show the effective Git identity and its origins")]
    Show {
        #[command(flatten)]
        cloned: Cloned,
    },
    #[command(about = "Use a profile for this repository")]
    Set {
        #[arg(value_name = "profile")]
        profile: String,
        #[command(flatten)]
        cloned: Cloned,
    },
    #[command(about = "Remove the repository's profile exception")]
    Unset {
        #[command(flatten)]
        cloned: Cloned,
    },
}

#[derive(Subcommand)]
enum TagCommand {
    #[command(about = "Add a tag to a repository")]
    Add {
        #[arg(
            value_name = "tag",
            value_parser = crate::tags::parse,
            help = "Letters, digits, '-', '_' and '.' (case-sensitive)"
        )]
        tag: String,
        #[command(flatten)]
        cloned: Cloned,
    },
    #[command(about = "Remove a tag from a repository")]
    Remove {
        #[arg(
            value_name = "tag",
            value_parser = crate::tags::parse,
            help = "Letters, digits, '-', '_' and '.' (case-sensitive)"
        )]
        tag: String,
        #[command(flatten)]
        cloned: Cloned,
    },
    #[command(about = "Show the tags of a repository and whether it is frozen")]
    Show {
        #[command(flatten)]
        cloned: Cloned,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    #[command(about = "Create a YAML config in the selected directory, or use --toml for TOML")]
    Init {
        #[arg(
            long,
            help = "Create forgemap.config.toml instead of the legacy YAML file"
        )]
        toml: bool,
        #[arg(long, value_name = "out", help = "Directory for the new config")]
        out: Option<PathBuf>,
        #[arg(long, help = "Overwrite the selected config if it already exists")]
        force: bool,
    },
    #[command(about = "Validate a selected config without changing it")]
    Validate {
        #[command(flatten)]
        config_path: ConfigPath,
    },
    #[command(about = "Preview YAML or JSON as TOML, or show TS/JS migration guidance")]
    Migrate {
        #[arg(long, conflicts_with_all = ["resume", "restore"], help = "Write TOML and move the original to a backup")]
        apply: bool,
        #[arg(
            long,
            conflicts_with = "restore",
            help = "Finish a recorded, interrupted switch"
        )]
        resume: bool,
        #[arg(
            long,
            help = "Restore the exact original from a recorded, interrupted switch"
        )]
        restore: bool,
        #[arg(long, value_name = "config", help = "Path to the config to migrate")]
        config: Option<PathBuf>,
    },
    #[command(about = "Print the resolved forgemap config and its source path")]
    Show {
        #[command(flatten)]
        config_path: ConfigPath,
    },
}

#[derive(Subcommand)]
enum ForgeCommand {
    #[command(about = "Add a forge to the config (prompts for anything not passed)")]
    Add {
        #[arg(value_name = "key", help = "Forge key, e.g. github or work")]
        key: Option<String>,
        #[arg(long, value_name = "type", help = "type")]
        r#type: Option<String>,
        #[arg(long, value_name = "host", help = "Forge host, e.g. github.com")]
        host: Option<String>,
        #[arg(
            long,
            value_name = "dir",
            help = "Directory under root, e.g. comGithub"
        )]
        dir: Option<String>,
        #[arg(long, value_name = "protocol", help = "protocol")]
        protocol: Option<String>,
        #[arg(long, help = "Set this forge as the default")]
        default: bool,
        #[command(flatten)]
        forge_file: ForgeFile,
    },
    #[command(about = "Edit an existing forge (prompts for fields when none are passed)")]
    Edit {
        #[arg(value_name = "key", help = "Forge key to edit")]
        key: Option<String>,
        #[command(flatten)]
        forge_fields: ForgeFields,
        #[command(flatten)]
        forge_file: ForgeFile,
    },
    #[command(about = "Remove a forge from the config")]
    Remove {
        #[arg(value_name = "key", help = "Forge key to remove")]
        key: Option<String>,
        #[arg(
            long,
            value_name = "default",
            help = "When removing the default forge, reassign the default to this"
        )]
        default: Option<String>,
        #[command(flatten)]
        forge_file: ForgeFile,
    },
}

pub fn app<'a>(handler: impl FnOnce(ArgMatches, &Globals) -> Outcome + 'a) -> App<'a, ArgMatches> {
    let mut app = App::from_command(Cli::command(), handler);
    // Canonical paths only. Clap resolves aliases before format selection.
    for command in [
        "worktree",
        "worktree add",
        "worktree remove",
        "backup",
        "cd",
        "cleanup",
        "clone",
        "create",
        "completion",
        "delete",
        "exec",
        "fork",
        "freeze",
        "grep",
        "import",
        "info",
        "list",
        "mcp",
        "move",
        "open",
        "path",
        "pick",
        "profile apply",
        "profile show",
        "profile set",
        "profile unset",
        "restore",
        "self-update",
        "shell-init",
        "stats",
        "status",
        "sync",
        "tag add",
        "tag remove",
        "tag show",
        "unfreeze",
        "validate",
        "config init",
        "config show",
        "forge add",
        "forge edit",
        "forge remove",
    ] {
        app = app
            .format(command, "yaml")
            .legacy_json(command, Schema::Legacy);
    }
    // Neither command previously produced a JSON report. Reject legacy
    // selection before dispatch, in particular before migrate --apply.
    for command in ["config validate", "config migrate"] {
        app = app.format(command, "yaml");
    }
    for format in ["auto", "pretty", "path", "slug"] {
        app = app.format("list", format);
    }
    app.format("status", "pretty").format("import", "pretty")
}

pub fn command() -> Command {
    app(|_, _| unreachable!())
        .command()
        .expect("valid forgemap commands")
}
