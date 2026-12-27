use clap::{Parser, Subcommand, ValueEnum};
use rayon::prelude::*;
use std::collections::HashSet;
use std::error::Error;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use svelint::config::{CONFIG_FILE_NAME, Severity, SvelintConfig};
use svelint::line_index::LineIndex;
use svelint::linter::{self, LintDiagnostic, Linter, RuleOptions, SYNTAX_ERROR};
use svelint::parser;

#[derive(Parser)]
#[command(
    name = "svelint",
    version,
    about = "A fast Svelte linter powered by oxc"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the linter on Svelte files.
    Lint(LintArgs),
    /// Parse a Svelte file and dump the AST as JSON.
    Parse {
        file: PathBuf,
        /// Pretty-print the JSON output.
        #[arg(long, short)]
        pretty: bool,
        /// Which version of Svelte's AST to print.
        #[arg(long, value_enum, default_value_t = AstFormat::Legacy)]
        format: AstFormat,
    },
    /// Parse + lint (alias for lint).
    Check {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// List all available lint rules.
    Rules,
    /// Migrate an ESLint svelte config to svelint.config.json.
    Migrate {
        /// Path to ESLint config file (.eslintrc.json, eslint.config.json, etc.)
        file: PathBuf,
        /// Write output to svelint.config.json instead of stdout.
        #[arg(long, short)]
        write: bool,
    },
}

#[derive(clap::Args, Default)]
struct LintArgs {
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// Path to an svelint.config.json file.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Run all rules instead of just recommended ones.
    #[arg(long)]
    all_rules: bool,
    /// Auto-fix problems (where supported).
    #[arg(long)]
    fix: bool,
    /// Output results as JSON.
    #[arg(long)]
    json: bool,
    /// Suppress warnings, only show errors.
    #[arg(long, short)]
    quiet: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum AstFormat {
    /// The Svelte 4 AST.
    Legacy,
    /// The Svelte 5 AST.
    Modern,
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Lint(args) => cmd_lint(&args),
        Command::Check { paths } => cmd_lint(&LintArgs {
            paths,
            ..LintArgs::default()
        }),
        Command::Parse {
            file,
            pretty,
            format,
        } => cmd_parse(&file, pretty, format),
        Command::Rules => {
            cmd_rules();
            Ok(ExitCode::SUCCESS)
        }
        Command::Migrate { file, write } => cmd_migrate(&file, write),
    };
    result.unwrap_or_else(|error| {
        eprintln!("svelint: {error}");
        ExitCode::FAILURE
    })
}

struct FileDiagnostic {
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
    message: String,
    rule_name: &'static str,
    severity: Severity,
}

struct FileResult {
    path: String,
    diagnostics: Vec<FileDiagnostic>,
}

/// The config to use, and the directory its relative paths start from.
fn load_config(args: &LintArgs) -> Result<(SvelintConfig, PathBuf), Box<dyn Error>> {
    if let Some(path) = &args.config {
        let config = SvelintConfig::read(path)?;
        let directory = std::path::absolute(path)?
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        return Ok((config, directory));
    }
    // Look up from the first path.
    let first = std::path::absolute(args.paths.first().map_or(Path::new("."), PathBuf::as_path))?;
    let directory = match first.parent() {
        Some(parent) if !first.is_dir() => parent.to_path_buf(),
        _ => first,
    };
    Ok((SvelintConfig::load(&directory)?, directory))
}

fn build_linter(
    config: &SvelintConfig,
    config_dir: &Path,
    all_rules: bool,
) -> Result<Linter, Box<dyn Error>> {
    let linter = Linter::for_config(config, all_rules);

    #[cfg(feature = "custom-rules")]
    let linter = linter.with_custom_rules(svelint::custom_rules::load_custom_rules(
        &config.custom_rules,
        config_dir,
    )?);

    #[cfg(not(feature = "custom-rules"))]
    if !config.custom_rules.is_empty() {
        eprintln!(
            "svelint: warning: ignoring `customRules` in {}: this build doesn't include the `custom-rules` feature",
            config_dir.display()
        );
    }
    Ok(linter)
}

/// Point out parts of the config that have no effect, which are usually typos.
fn warn_about_unused_config(config: &SvelintConfig, linter: &Linter) {
    if let Some(path) = &config.ignored_file {
        eprintln!(
            "svelint: warning: ignoring {}: rename it to {CONFIG_FILE_NAME}",
            path.display()
        );
    }
    for key in &config.unknown_keys {
        eprintln!("svelint: warning: unknown config key `{key}`");
    }
    let built_in = linter::rules::all_rules();
    let known: HashSet<&str> = built_in
        .iter()
        .chain(linter.rules())
        .map(|rule| rule.name())
        .collect();
    let mut unknown: Vec<&str> = config
        .rules
        .keys()
        .map(String::as_str)
        // Without custom rules, the names of those are unknown to us.
        .filter(|name| cfg!(feature = "custom-rules") || name.starts_with("svelte/"))
        .filter(|name| !known.contains(name))
        .collect();
    unknown.sort_unstable();
    for name in unknown {
        eprintln!("svelint: warning: unknown rule `{name}` in config");
    }
}

fn cmd_lint(args: &LintArgs) -> Result<ExitCode, Box<dyn Error>> {
    let (config, config_dir) = load_config(args)?;
    let linter = build_linter(&config, &config_dir, args.all_rules)?;
    warn_about_unused_config(&config, &linter);

    let start = Instant::now();
    let (files, mut failures) = collect_lint_files(&args.paths);
    let file_count = files.len();
    let (results, errors): (Vec<_>, Vec<_>) = files
        .par_iter()
        .map(|path| {
            lint_file(&linter, &config, path, args.fix)
                .map_err(|error| format!("{}: {error}", path.display()))
        })
        .partition_map(|result| match result {
            Ok(result) => rayon::iter::Either::Left(result),
            Err(error) => rayon::iter::Either::Right(error),
        });
    failures.extend(errors);
    failures.sort();
    for failure in &failures {
        eprintln!("svelint: {failure}");
    }

    let count = |severity| {
        results
            .iter()
            .flat_map(|file| &file.diagnostics)
            .filter(|d| d.severity == severity)
            .count()
    };
    let error_count = count(Severity::Error);
    let warning_count = count(Severity::Warn);

    let mut shown = results;
    if args.quiet {
        for file in &mut shown {
            file.diagnostics.retain(|d| d.severity == Severity::Error);
        }
    }
    shown.retain(|file| !file.diagnostics.is_empty());
    shown.sort_by(|a, b| a.path.cmp(&b.path));

    let style = Style {
        enabled: !args.json && std::io::stderr().is_terminal(),
    };
    if args.json {
        println!("{:#}", to_json(&shown));
    } else {
        print_diagnostics(&shown, style);
    }
    if args.quiet {
        let errors = format!("{error_count} error(s)");
        eprintln!(
            "{} file(s) scanned in {}, {} and {} found.",
            style.paint(BOLD, &file_count.to_string()),
            style.paint(BOLD, &format!("{:.0?}", start.elapsed())),
            style.paint(
                if error_count > 0 {
                    BOLD_RED
                } else {
                    BOLD_GREEN
                },
                &errors
            ),
            style.paint(BOLD, &format!("{warning_count} warning(s)")),
        );
    } else if !args.json && !shown.is_empty() {
        let summary = format!(
            "{} problem(s) in {} file(s): {error_count} error(s), {warning_count} warning(s).",
            error_count + warning_count,
            shown.len(),
        );
        let color = if error_count > 0 {
            BOLD_RED
        } else {
            BOLD_YELLOW
        };
        eprintln!("\n{}", style.paint(color, &summary));
    }

    Ok(if error_count > 0 || !failures.is_empty() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// A fix can expose another one. ESLint stops after the same number of passes.
const MAX_FIX_PASSES: usize = 10;

fn lint_file(
    linter: &Linter,
    config: &SvelintConfig,
    path: &Path,
    fix: bool,
) -> Result<FileResult, Box<dyn Error + Send + Sync>> {
    let original = std::fs::read_to_string(path)?;
    let mut source = original.clone();
    let mut diagnostics = lint_source(linter, config, path, &source)?;
    if fix {
        for _ in 0..MAX_FIX_PASSES {
            let fixed = linter::apply_fixes(&source, &diagnostics);
            if fixed == source {
                break;
            }
            diagnostics = lint_source(linter, config, path, &fixed)?;
            source = fixed;
        }
        if source != original {
            std::fs::write(path, &source).map_err(|error| format!("could not write: {error}"))?;
        }
    }

    let lines = LineIndex::new(&source);
    let position = |offset: u32| {
        let (line, column) = lines.line_column(offset as usize);
        (line + 1, column + 1)
    };
    let diagnostics = diagnostics
        .into_iter()
        .map(|d| {
            let (line, col) = position(d.span.start);
            let (end_line, end_col) = position(d.span.end);
            FileDiagnostic {
                line,
                col,
                end_line,
                end_col,
                message: d.message,
                rule_name: d.rule_name,
                severity: diagnostic_severity(config, d.rule_name),
            }
        })
        .collect();
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Ok(FileResult {
        path: path.display().to_string(),
        diagnostics,
    })
}

/// Lint one file's text. A bug in one rule must not stop the other files.
fn lint_source(
    linter: &Linter,
    config: &SvelintConfig,
    path: &Path,
    source: &str,
) -> Result<Vec<LintDiagnostic>, &'static str> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        linter.lint(
            &path.to_string_lossy(),
            source,
            &RuleOptions::Project(config),
        )
    }))
    .map_err(|_| "internal error while linting")
}

fn diagnostic_severity(config: &SvelintConfig, rule_name: &str) -> Severity {
    if rule_name == SYNTAX_ERROR {
        return Severity::Error;
    }
    config.severity(rule_name).unwrap_or(Severity::Warn)
}

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Off | Severity::Warn => "warning",
    }
}

fn to_json(results: &[FileResult]) -> serde_json::Value {
    results
        .iter()
        .flat_map(|file| file.diagnostics.iter().map(move |d| (file, d)))
        .map(|(file, d)| {
            serde_json::json!({
                "file": file.path,
                "rule": d.rule_name,
                "severity": severity_label(d.severity),
                "message": d.message,
                "line": d.line,
                "column": d.col,
                "endLine": d.end_line,
                "endColumn": d.end_col,
            })
        })
        .collect()
}

const BOLD: &str = "1";
const DIM: &str = "2";
const UNDERLINE: &str = "4";
const RED: &str = "31";
const YELLOW: &str = "33";
const BOLD_RED: &str = "1;31";
const BOLD_GREEN: &str = "1;32";
const BOLD_YELLOW: &str = "1;33";

/// Terminal styling, or none when the output isn't a terminal.
#[derive(Clone, Copy)]
struct Style {
    enabled: bool,
}

impl Style {
    fn paint(self, code: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
}

fn print_diagnostics(results: &[FileResult], style: Style) {
    for file in results {
        // An underlined path is clickable in VS Code.
        eprintln!("\n{}", style.paint(UNDERLINE, &file.path));

        let locations: Vec<String> = file
            .diagnostics
            .iter()
            .map(|d| format!("{}:{}", d.line, d.col))
            .collect();
        let width = locations.iter().map(String::len).max().unwrap_or(0);
        for (d, location) in file.diagnostics.iter().zip(&locations) {
            let color = if d.severity == Severity::Error {
                RED
            } else {
                YELLOW
            };
            eprintln!(
                "  {}  {}  {}  {}",
                style.paint(DIM, &format!("{location:<width$}")),
                style.paint(color, severity_label(d.severity)),
                d.message,
                style.paint(DIM, d.rule_name),
            );
        }
    }
}

fn read_file(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn cmd_parse(file: &Path, pretty: bool, format: AstFormat) -> Result<ExitCode, Box<dyn Error>> {
    use svelint::parser::serialize::{to_legacy_json, to_modern_json};

    let source = read_file(file)?;
    let allocator = oxc::allocator::Allocator::default();
    let result = parser::parse(&source, &allocator);
    for error in &result.errors {
        eprintln!("Parse error: {error}");
    }

    let json = match format {
        AstFormat::Legacy => to_legacy_json(&result.ast, &source),
        AstFormat::Modern => to_modern_json(&result.ast, &source),
    };
    if pretty {
        println!("{json:#}");
    } else {
        println!("{json}");
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_rules() {
    let rules = linter::rules::all_rules();
    let mark = |on: bool| if on { "  *  " } else { "     " };

    println!("{:<50} {:>5}  {:>5}", "Rule", "Rec", "Fix");
    println!("{}", "-".repeat(65));
    for rule in &rules {
        println!(
            "{:<50} {:>5}  {:>5}",
            rule.name(),
            mark(rule.is_recommended()),
            mark(rule.is_fixable())
        );
    }
    println!(
        "\n{} rules total ({} recommended)",
        rules.len(),
        rules.iter().filter(|rule| rule.is_recommended()).count()
    );
}

fn cmd_migrate(file: &Path, write: bool) -> Result<ExitCode, Box<dyn Error>> {
    let content = read_file(file)?;

    // Try to extract JSON from JS/MJS config files (common flat config pattern)
    let is_javascript = file
        .extension()
        .is_some_and(|e| e == "mjs" || e == "js" || e == "cjs");
    let config = if is_javascript {
        eprintln!(
            "Note: JS config files are partially supported. Only inline JSON objects with svelte rules will be extracted."
        );
        eprintln!("For best results, export your ESLint config as JSON first:");
        eprintln!("  npx eslint --print-config yourfile.svelte > eslint-resolved.json");
        eprintln!("  svelint migrate eslint-resolved.json");
        SvelintConfig::from_eslint(&extract_rules_from_js(&content))
    } else {
        SvelintConfig::from_eslint(&content)
    }
    .map_err(|error| format!("could not convert {}: {error}", file.display()))?;

    // Detect custom plugin rules and classify them
    emit_custom_rule_hints(&content, file.parent().unwrap_or(Path::new(".")));

    if config.rules.is_empty() {
        return Err("no svelte/* rules found in the config".into());
    }

    if write {
        std::fs::write(CONFIG_FILE_NAME, config.to_json())
            .map_err(|error| format!("could not write {CONFIG_FILE_NAME}: {error}"))?;
        eprintln!("Wrote {CONFIG_FILE_NAME} ({} rules)", config.rules.len());
    } else {
        println!("{}", config.to_json());
    }
    Ok(ExitCode::SUCCESS)
}

/// ESTree visitor keys that signal a JS/TS-only rule.
const JS_ONLY_VISITORS: &[&str] = &[
    "ImportDeclaration",
    "ExportNamedDeclaration",
    "ExportDefaultDeclaration",
    "ExportAllDeclaration",
    "VariableDeclaration",
    "VariableDeclarator",
    "FunctionDeclaration",
    "FunctionExpression",
    "ArrowFunctionExpression",
    "ClassDeclaration",
    "ClassExpression",
    "CallExpression",
    "MemberExpression",
    "TSSatisfiesExpression",
    "TSAsExpression",
    "TSTypeAnnotation",
    "TSTypeReference",
    "Program:exit",
];

/// Svelte-specific visitor keys used by eslint-plugin-svelte rules.
const SVELTE_VISITORS: &[&str] = &[
    "SvelteElement",
    "SvelteStartTag",
    "SvelteEndTag",
    "SvelteAttribute",
    "SvelteDirective",
    "SvelteSpecialDirective",
    "SvelteIfBlock",
    "SvelteEachBlock",
    "SvelteAwaitBlock",
    "SvelteKeyBlock",
    "SvelteText",
    "SvelteMustacheTag",
    "SvelteRawMustacheTag",
    "SvelteSnippetBlock",
    "SvelteRenderTag",
    "SvelteDebugTag",
    "SvelteConstTag",
    "SvelteDeclarationTag",
    "SvelteScriptElement",
    "SvelteStyleElement",
    "SvelteFragment",
];

#[derive(Debug, PartialEq)]
enum RuleLayer {
    JsTsOnly,
    SvelteTemplate,
    Mixed,
    Unknown,
}

fn classify_rule_file(source: &str) -> RuleLayer {
    let has_svelte = SVELTE_VISITORS.iter().any(|v| source.contains(v));
    let has_js = JS_ONLY_VISITORS.iter().any(|v| source.contains(v));
    match (has_svelte, has_js) {
        (true, true) => RuleLayer::Mixed,
        (true, false) => RuleLayer::SvelteTemplate,
        (false, true) => RuleLayer::JsTsOnly,
        (false, false) => RuleLayer::Unknown,
    }
}

/// Scan the ESLint config source for custom rule file references and emit migration hints.
fn emit_custom_rule_hints(config_source: &str, config_dir: &Path) {
    // Find local plugin/rule file references: require('./...') or import '...' paths ending in .js/.ts/.cjs/.mjs
    let mut rule_files: Vec<String> = Vec::new();
    for line in config_source.lines() {
        for pattern in &["require('", "require(\"", "from '", "from \""] {
            if let Some(start) = line.find(pattern) {
                let rest = &line[start + pattern.len()..];
                let quote = if pattern.ends_with('\'') { '\'' } else { '"' };
                if let Some(end) = rest.find(quote) {
                    let path = &rest[..end];
                    if (path.starts_with("./") || path.starts_with("../"))
                        && Path::new(path)
                            .extension()
                            .is_some_and(|e| ["js", "ts", "cjs", "mjs"].iter().any(|x| e == *x))
                    {
                        rule_files.push(path.to_string());
                    }
                }
            }
        }
    }
    rule_files.sort();
    rule_files.dedup();

    for rel_path in &rule_files {
        let full_path = config_dir.join(rel_path.trim_start_matches("./"));
        let source = match std::fs::read_to_string(&full_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        match classify_rule_file(&source) {
            RuleLayer::JsTsOnly => {
                eprintln!(
                    "\nCustom rule file {} uses only JS/TS visitors — svelint is the wrong layer.",
                    rel_path
                );
                eprintln!(
                    "  Implement it as an oxlint JS plugin instead: https://oxc.rs/docs/guide/usage/linter/plugins"
                );
            }
            RuleLayer::Mixed => {
                eprintln!(
                    "\nCustom rule file {} uses both Svelte template and JS/TS visitors.",
                    rel_path
                );
                eprintln!(
                    "  Split it: template checks → svelint custom rule, script checks → oxlint plugin."
                );
            }
            RuleLayer::SvelteTemplate => {
                eprintln!(
                    "\nCustom rule file {} uses Svelte template visitors — migrate to an svelint custom rule.",
                    rel_path
                );
                eprintln!("  See: docs/custom-rules.md");
            }
            RuleLayer::Unknown => {}
        }
    }
}

/// Best-effort extraction of svelte rules from a JS config file.
fn extract_rules_from_js(content: &str) -> String {
    let mut rules = serde_json::Map::new();
    // Find patterns like "svelte/rule-name": "error" or 'svelte/rule-name': ['error', {...}]
    for line in content.lines() {
        let trimmed = line.trim().trim_end_matches(',');
        // Match: "svelte/rule-name": value  or  'svelte/rule-name': value
        for quote in &["\"", "'"] {
            let prefix = format!("{}svelte/", quote);
            if let Some(start) = trimmed.find(&prefix) {
                let after = &trimmed[start + 1..]; // skip opening quote
                if let Some(end) = after.find(*quote) {
                    let rule_name = &after[..end];
                    // Find the value after :
                    let rest = &after[end + 1..].trim_start();
                    if let Some(rest) = rest.strip_prefix(':') {
                        let val = rest.trim().trim_end_matches(',');
                        // Try to parse as JSON
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(val) {
                            rules.insert(
                                format!(
                                    "svelte/{}",
                                    rule_name.strip_prefix("svelte/").unwrap_or(rule_name)
                                ),
                                v,
                            );
                        } else {
                            // Try with quotes normalized
                            let normalized = val.replace('\'', "\"");
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&normalized) {
                                rules.insert(
                                    format!(
                                        "svelte/{}",
                                        rule_name.strip_prefix("svelte/").unwrap_or(rule_name)
                                    ),
                                    v,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    let obj = serde_json::json!({ "rules": rules });
    serde_json::to_string(&obj).unwrap_or_default()
}

/// The files to lint in `paths`, and the problems found while looking for them.
fn collect_lint_files(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<String>) {
    const EXTENSIONS: [&str; 5] = ["svelte", "js", "ts", "mjs", "mts"];
    const SKIPPED: [&str; 5] = ["node_modules", ".svelte-kit", "build", "dist", ".git"];

    let mut files = Vec::new();
    let mut failures = Vec::new();
    let mut stack = Vec::new();
    for path in paths {
        match path.metadata() {
            Ok(_) => stack.push(path.clone()),
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    while let Some(path) = stack.pop() {
        if path.is_file() {
            if path
                .extension()
                .is_some_and(|extension| EXTENSIONS.iter().any(|e| extension == *e))
            {
                files.push(path);
            }
        } else if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|name| SKIPPED.iter().any(|skipped| name == *skipped))
            {
                continue;
            }
            match std::fs::read_dir(&path) {
                Ok(entries) => stack.extend(entries.flatten().map(|entry| entry.path())),
                Err(error) => failures.push(format!("{}: {error}", path.display())),
            }
        }
    }
    (files, failures)
}
