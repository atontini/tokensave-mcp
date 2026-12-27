//! Named values for the hook handlers in `hooks.rs`: the phrase tables of the
//! Agent/Task prompt classifier, and the per-agent hook envelopes.
//!
//! All phrase entries are lowercase: the classifier lowercases the prompt (ASCII)
//! before matching.
//! Named values for the hook handlers in `hooks.rs`: the phrase tables of
//! the Agent/Task prompt classifier, and the prompt-submit deadline.
//!
//! All phrase entries are lowercase: the classifier lowercases the prompt
//! (ASCII) before matching.

use std::time::Duration;

/// Longest time a prompt-submit hook waits for its local-counter reset
/// before it gives up and returns (#1389). Agents discard the output of a
/// hook that overruns their own timeout (30 s in Claude Code), and a busy
/// database can otherwise hold the hook for SQLite's two-minute busy timeout.
pub(super) const PROMPT_SUBMIT_DEADLINE: Duration = Duration::from_secs(2);

/// Name of the thread that runs a bounded local-counter reset.
pub(super) const COUNTER_RESET_THREAD_NAME: &str = "tokensave-counter-reset";

/// Phrases that only describe code research, so they redirect an untyped
/// agent on their own.
pub(super) const CODE_RESEARCH_PHRASES: &[&str] = &[
    "codebase structure",
    "codebase architecture",
    "codebase overview",
    "source files contents",
    "entire codebase",
    "call graph",
    "call path",
    "call chain",
    "symbol relat",
    "symbol lookup",
    "who calls",
    "callers of",
    "callees of",
];

/// Generic reading or exploration phrases. They also describe non-code work
/// (for example "read every listed file" for OCR text, #1078), so they
/// redirect only when the prompt also contains a [`CODE_CONTEXT_WORDS`] word.
pub(super) const GENERIC_EXPLORATION_PHRASES: &[&str] = &[
    "explore",
    "read every",
    "full contents",
    "architecture and structure",
];

/// Whole words that tie a generic exploration phrase to source code. Matched
/// as complete words, so "decode" or "classify" do not count as "code" or
/// "class".
pub(super) const CODE_CONTEXT_WORDS: &[&str] = &[
    "code",
    "codebase",
    "source",
    "sources",
    "src",
    "repo",
    "repository",
    "function",
    "functions",
    "method",
    "methods",
    "symbol",
    "symbols",
    "class",
    "classes",
    "module",
    "modules",
    "struct",
    "structs",
    "crate",
    "crates",
    "package",
    "packages",
    "implementation",
    "implementations",
];

/// Commands and short options recognized by Claude's Bash search advice.
pub(super) const BASH_ADVISORY_GREP_TOOLS: &[&str] = &["grep", "rg", "ag"];
pub(super) const BASH_ADVISORY_GREP_FLAGS: &str = "nrRw";

/// Variable declaration prefixes understood by Claude's Bash search advice.
pub(super) const JS_VARIABLE_DECLARATION_KEYWORDS: &[&str] = &["const", "let", "var"];

/// Restores native Grep redirects for Claude Code sessions that require them.
pub(super) const CLAUDE_STRICT_GREP_ENV: &str = "TOKENSAVE_CLAUDE_STRICT_GREP";

// C# keywords that can appear alone in text searches. Contextual keywords
// may also name symbols, so an unqualified search in C# stays native.
pub(super) const CSHARP_SEARCH_KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "base",
    "bool",
    "break",
    "by",
    "byte",
    "case",
    "catch",
    "char",
    "checked",
    "class",
    "const",
    "continue",
    "decimal",
    "default",
    "delegate",
    "do",
    "double",
    "else",
    "enum",
    "event",
    "explicit",
    "extern",
    "false",
    "finally",
    "fixed",
    "float",
    "for",
    "foreach",
    "from",
    "get",
    "global",
    "goto",
    "group",
    "if",
    "implicit",
    "in",
    "init",
    "int",
    "interface",
    "internal",
    "into",
    "is",
    "join",
    "let",
    "lock",
    "long",
    "nameof",
    CSHARP_NAMESPACE_KEYWORD,
    "new",
    "null",
    "object",
    "operator",
    "orderby",
    "out",
    "override",
    "params",
    "partial",
    "private",
    "protected",
    "public",
    "readonly",
    "record",
    "ref",
    "required",
    "return",
    "sbyte",
    "sealed",
    "select",
    "set",
    "short",
    "sizeof",
    "stackalloc",
    "static",
    "string",
    "struct",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "uint",
    "ulong",
    "unchecked",
    "unsafe",
    "ushort",
    "using",
    "value",
    "var",
    "virtual",
    "void",
    "volatile",
    "when",
    "where",
    "while",
    "with",
    "yield",
];
pub(super) const CSHARP_SEARCH_TYPES: &[&str] = &["cs", "csharp"];

pub(super) const CSHARP_NAMESPACE_KEYWORD: &str = "namespace";

pub(super) const POWERSHELL_MAX_COMMAND_BYTES: usize = 8 * 1024;
pub(super) const POWERSHELL_SEARCH_NAMES: &[&str] = &["Select-String", "sls"];
pub(super) const POWERSHELL_SHELL_NAMES: &[&str] =
    &["powershell", "powershell.exe", "pwsh", "pwsh.exe"];

/// How the advisory `Select-String` classifier treats a bound parameter (#1289).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PowerShellParameter {
    /// `-Pattern`: the searched text.
    Pattern,
    /// `-Path`: paths that may contain wildcards.
    Path,
    /// `-LiteralPath`: paths taken verbatim.
    LiteralPath,
    /// A switch that does not change which definitions the search can find.
    Switch,
    /// A parameter whose literal value does not change which files are read
    /// or which lines match a single identifier.
    Value,
    /// A parameter that changes matching, input or path filtering semantics,
    /// or has side effects. The search stays native without advice.
    Unsupported,
}

/// `Select-String` parameters plus the PowerShell common parameters, so that
/// abbreviated names resolve, or are found to be ambiguous, as in PowerShell.
pub(super) const POWERSHELL_SEARCH_PARAMETERS: &[(&str, PowerShellParameter)] = &[
    ("AllMatches", PowerShellParameter::Switch),
    ("CaseSensitive", PowerShellParameter::Switch),
    ("Context", PowerShellParameter::Value),
    ("Culture", PowerShellParameter::Unsupported),
    ("Debug", PowerShellParameter::Switch),
    ("Encoding", PowerShellParameter::Value),
    ("ErrorAction", PowerShellParameter::Value),
    ("ErrorVariable", PowerShellParameter::Unsupported),
    ("Exclude", PowerShellParameter::Unsupported),
    ("Include", PowerShellParameter::Unsupported),
    ("InformationAction", PowerShellParameter::Value),
    ("InformationVariable", PowerShellParameter::Unsupported),
    ("InputObject", PowerShellParameter::Unsupported),
    ("List", PowerShellParameter::Switch),
    ("LiteralPath", PowerShellParameter::LiteralPath),
    ("NoEmphasis", PowerShellParameter::Switch),
    ("NotMatch", PowerShellParameter::Unsupported),
    ("OutBuffer", PowerShellParameter::Value),
    ("OutVariable", PowerShellParameter::Unsupported),
    ("Path", PowerShellParameter::Path),
    ("Pattern", PowerShellParameter::Pattern),
    ("PipelineVariable", PowerShellParameter::Unsupported),
    ("ProgressAction", PowerShellParameter::Value),
    ("Quiet", PowerShellParameter::Switch),
    ("Raw", PowerShellParameter::Switch),
    ("SimpleMatch", PowerShellParameter::Switch),
    ("Verbose", PowerShellParameter::Switch),
    ("WarningAction", PowerShellParameter::Value),
    ("WarningVariable", PowerShellParameter::Unsupported),
];

/// Parameter aliases, which PowerShell matches exactly rather than by prefix.
pub(super) const POWERSHELL_SEARCH_PARAMETER_ALIASES: &[(&str, &str)] = &[
    ("db", "Debug"),
    ("ea", "ErrorAction"),
    ("ev", "ErrorVariable"),
    ("infa", "InformationAction"),
    ("iv", "InformationVariable"),
    ("LP", "LiteralPath"),
    ("ob", "OutBuffer"),
    ("ov", "OutVariable"),
    ("proga", "ProgressAction"),
    ("PSPath", "LiteralPath"),
    ("pv", "PipelineVariable"),
    ("vb", "Verbose"),
    ("wa", "WarningAction"),
    ("wv", "WarningVariable"),
];

/// Characters that make a `-Path` value a wildcard pattern.
pub(super) const POWERSHELL_WILDCARD_CHARS: [char; 3] = ['*', '?', '['];
/// Separators PowerShell accepts between path components.
pub(super) const POWERSHELL_PATH_SEPARATORS: [char; 2] = ['/', '\\'];
/// GNU grep short switches that take no argument and can precede `-r` or `-R` in a cluster.
pub(super) const GREP_NO_VALUE_FLAGS: &str = "EFGPVabchilnorsvwxzHLRZqI";

/// Antigravity `PreToolUse` protojson field names and decision values (#1262, #1285).
pub(super) const ANTIGRAVITY_HOOK_EVENT_KEY: &str = "hookEventName";
pub(super) const ANTIGRAVITY_PRE_TOOL_USE_EVENT: &str = "PreToolUse";
pub(super) const ANTIGRAVITY_CONVERSATION_ID_KEY: &str = "conversationId";
pub(super) const ANTIGRAVITY_LAST_USER_INPUT_KEY: &str = "lastUserInput";
pub(super) const ANTIGRAVITY_TOOL_CALL_KEY: &str = "toolCall";
pub(super) const ANTIGRAVITY_TOOL_NAME_KEY: &str = "name";
pub(super) const ANTIGRAVITY_TOOL_ARGS_KEY: &str = "args";
pub(super) const ANTIGRAVITY_RUN_COMMAND_TOOL: &str = "run_command";
pub(super) const ANTIGRAVITY_GREP_SEARCH_TOOL: &str = "grep_search";
pub(super) const ANTIGRAVITY_FIND_BY_NAME_TOOL: &str = "find_by_name";
pub(super) const ANTIGRAVITY_COMMAND_LINE_ARG: &str = "CommandLine";
pub(super) const ANTIGRAVITY_GREP_QUERY_ARG: &str = "Query";
pub(super) const ANTIGRAVITY_GREP_SEARCH_PATH_ARG: &str = "SearchPath";
pub(super) const ANTIGRAVITY_GREP_INCLUDES_ARG: &str = "Includes";
pub(super) const ANTIGRAVITY_FIND_DIRECTORY_ARG: &str = "SearchDirectory";
pub(super) const ANTIGRAVITY_FIND_PATTERN_ARG: &str = "Pattern";
pub(super) const ANTIGRAVITY_FIND_EXTENSIONS_ARG: &str = "Extensions";
pub(super) const ANTIGRAVITY_DECISION_KEY: &str = "decision";
pub(super) const ANTIGRAVITY_DECISION_ALLOW: &str = "allow";
pub(super) const ANTIGRAVITY_DECISION_DENY: &str = "deny";
pub(super) const ANTIGRAVITY_REASON_KEY: &str = "reason";

/// Explicit user instructions in Antigravity `lastUserInput` that ask for a
/// native search tool or command directly (#1285). Matched case-insensitively
/// against whole-phrase triggers so ordinary prompts like "find callers of X"
/// are never exempted.
pub(super) const ANTIGRAVITY_EXPLICIT_NATIVE_SEARCH_PHRASES: &[&str] = &[
    "use rg",
    "run rg",
    "use ripgrep",
    "run ripgrep",
    "use grep",
    "run grep",
    "use git grep",
    "run git grep",
    "use grep_search",
    "run grep_search",
    "use find_by_name",
    "run find_by_name",
    "tokensave_disable_grep_hook",
];

/// Codex hook-event key naming the tool call a `PreToolUse` event belongs to.
pub(super) const CODEX_TOOL_USE_ID_KEY: &str = "tool_use_id";
/// Longest `tool_use_id` a claim accepts; longer ids are not deduplicated.
pub(super) const CODEX_MAX_TOOL_USE_ID_LEN: usize = 256;
/// Directory in the project state directory holding Codex tool-call claims
/// (#1179).
pub(super) const CODEX_CLAIMS_DIRNAME: &str = "codex-hook-claims";
/// Hex digits of the SHA-256 digest used as a claim's file name.
pub(super) const CODEX_CLAIM_NAME_HEX_LEN: usize = 32;
/// Age after which a claim is removed. Hook processes for one call run within
/// seconds of each other.
pub(super) const CODEX_CLAIM_TTL: std::time::Duration = std::time::Duration::from_mins(10);
/// Most claim-directory entries one hook call examines while removing expired
/// claims.
pub(super) const CODEX_CLAIM_SWEEP_LIMIT: usize = 64;

/// The inline variable that turns the search guardrail off for one command.
pub(super) const DISABLE_GREP_HOOK_ENV: &str = "TOKENSAVE_DISABLE_GREP_HOOK";

/// Command names the search guardrail can act on (#1338). The inline opt-out
/// has no effect on a command that runs none of them.
pub(super) const GUARDED_SEARCH_COMMANDS: &[&str] = &[
    "grep", "egrep", "fgrep", "zgrep", "rg", "ag", "ack", "find", "fd",
];

/// Advice for an inline opt-out on a command the guardrail never intercepts
/// (#1338). It does not block the command.
pub(super) const MISPLACED_OPT_OUT_ADVICE: &str = "TOKENSAVE_DISABLE_GREP_HOOK=1 has no \
effect here: this command runs no grep, rg, git grep or find, and tokensave never intercepts \
it. Leave the prefix off commands such as ls, git log or test runners. Use it only to rerun a \
grep, rg or git grep search that tokensave redirected; for logs, docs or config, name the file \
type instead (for example --include='*.md').";

/// Kilo CLI guardrail envelope, as the plugin installed by the CLI relays it:
/// `{ tool, args, cwd, session_id }`.
pub(super) const KILO_TOOL_KEY: &str = "tool";
pub(super) const KILO_ARGS_KEY: &str = "args";

/// Kilo CLI native tools the guardrail classifies; every other tool passes.
pub(super) const KILO_GREP_TOOL: &str = "grep";
pub(super) const KILO_GLOB_TOOL: &str = "glob";
pub(super) const KILO_BASH_TOOL: &str = "bash";

/// Kilo's `grep` file filter, which Claude's `Grep` calls `glob`.
pub(super) const KILO_GREP_INCLUDE_KEY: &str = "include";

/// Kilo's `bash` working directory argument.
pub(super) const KILO_BASH_WORKDIR_KEY: &str = "workdir";

/// OpenCode V2 name for the native shell tool.
pub(super) const OPENCODE_SHELL_TOOL: &str = "shell";

/// Largest OpenCode plugin event the stdin adapter reads.
pub(super) const OPENCODE_STDIN_LIMIT_BYTES: u64 = 1024 * 1024;
