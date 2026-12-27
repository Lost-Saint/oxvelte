//! Custom rule support via embedded JavaScript engine (boa).
//!
//! Users write lint rules in JavaScript and reference them in `svelint.config.json`:
//!
//! ```json
//! { "customRules": ["./rules/*.js"] }
//! ```
//!
//! Rule file format:
//! ```javascript
//! export default {
//!   name: "custom/no-div-without-class",
//!   run(ctx) {
//!     ctx.walk((node) => {
//!       if (node.type === "Element" && node.name === "div") {
//!         const hasClass = node.attributes.some(a =>
//!           a.type === "NormalAttribute" && a.name === "class"
//!         );
//!         if (!hasClass) {
//!           ctx.diagnostic("div must have a class attribute", node.span);
//!         }
//!       }
//!     });
//!   }
//! };
//! ```

use crate::linter::{Fix, LintContext, Rule};
use boa_engine::{Context, Source};
use oxc::span::Span;
use serde_json::Value;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Why a custom rule can't be loaded or run.
#[derive(Debug, Error)]
pub enum CustomRuleError {
    #[error("could not load custom rule {}: {source}", path.display())]
    Load {
        path: PathBuf,
        source: Box<CustomRuleError>,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("could not pass the file to the rule: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("{0}")]
    JavaScript(String),
    #[error("a rule file must use `export default {{ ... }}` or `module.exports = {{ ... }}`")]
    NoExport,
    #[error("a rule must have a `name`")]
    NoName,
}

impl From<boa_engine::JsError> for CustomRuleError {
    fn from(error: boa_engine::JsError) -> Self {
        // `JsError` can hold values of its engine, which can't leave the thread.
        Self::JavaScript(error.to_string())
    }
}

/// A lint rule implemented in JavaScript, executed via boa_engine.
pub struct ScriptRule {
    name: &'static str,
    source: String,
}

impl Rule for ScriptRule {
    fn name(&self) -> &'static str {
        self.name
    }
    fn is_fixable(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        if let Err(e) = self.run_js(ctx) {
            eprintln!("svelint: error in custom rule {}: {}", self.name, e);
        }
    }
}

#[derive(serde::Deserialize)]
struct JsDiag {
    message: String,
    start: u32,
    end: u32,
    #[serde(rename = "fixStart")]
    fix_start: Option<u32>,
    #[serde(rename = "fixEnd")]
    fix_end: Option<u32>,
    #[serde(rename = "fixReplacement")]
    fix_replacement: Option<String>,
}

impl ScriptRule {
    fn run_js(&self, ctx: &mut LintContext) -> Result<(), CustomRuleError> {
        let mut js = Context::default();

        let ast_json = serde_json::to_string(&ctx.ast)?;
        let source_json = serde_json::to_string(ctx.source)?;
        let options_json = ctx
            .config
            .options
            .as_ref()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "null".to_string());
        let settings_json = ctx
            .config
            .settings
            .as_ref()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "null".to_string());
        let file_path_json = ctx.file_path.as_ref().map_or_else(
            || "null".to_string(),
            |path| Value::from(path.as_str()).to_string(),
        );

        let script = format!(
            "{prelude}\n\
             var __ast = {ast};\n\
             var __source = {source};\n\
             var __options = {options};\n\
             var __settings = {settings};\n\
             var __filePath = {file_path};\n\
             var __diagnostics = [];\n\
             var __ctx = {{\n\
               ast: __ast,\n\
               source: __source,\n\
               filePath: __filePath,\n\
               options: __options,\n\
               settings: __settings,\n\
               walk: function(visitor) {{ __walk(__ast.html.nodes, visitor); }},\n\
               diagnostic: function(message, span) {{\n\
                 __diagnostics.push({{ message: String(message), start: span.start, end: span.end }});\n\
               }},\n\
               diagnosticWithFix: function(message, span, fix) {{\n\
                 __diagnostics.push({{\n\
                   message: String(message), start: span.start, end: span.end,\n\
                   fixStart: fix.span.start, fixEnd: fix.span.end,\n\
                   fixReplacement: String(fix.replacement)\n\
                 }});\n\
               }}\n\
             }};\n\
             {rule_code}\n\
             __rule.run(__ctx);\n\
             JSON.stringify(__diagnostics);",
            prelude = JS_PRELUDE,
            ast = ast_json,
            source = source_json,
            options = options_json,
            settings = settings_json,
            file_path = file_path_json,
            rule_code = self.source,
        );

        let result = js.eval(Source::from_bytes(script.as_bytes()))?;
        let json_str = result.to_string(&mut js)?.to_std_string_escaped();

        let diags: Vec<JsDiag> = serde_json::from_str(&json_str).unwrap_or_default();

        for d in diags {
            let span = Span::new(d.start, d.end);
            match (d.fix_start, d.fix_end, d.fix_replacement) {
                (Some(fs), Some(fe), Some(fr)) => {
                    ctx.diagnostic_with_fix(
                        d.message,
                        span,
                        Fix {
                            span: Span::new(fs, fe),
                            replacement: fr,
                        },
                    );
                }
                _ => ctx.diagnostic(d.message, span),
            }
        }

        Ok(())
    }
}

/// JS helper code injected before rule execution. Provides the `walk` function
/// that recursively visits all template nodes, matching Rust's `walk_template_nodes`.
const JS_PRELUDE: &str = r#"
function __walk(nodes, fn) {
  if (!Array.isArray(nodes)) return;
  for (var i = 0; i < nodes.length; i++) __visit(nodes[i], fn);
}
function __visit(n, fn) {
  if (!n || typeof n !== "object" || !n.type) return;
  fn(n);
  if (n.children) __walk(n.children, fn);
  if (n.consequent && n.consequent.nodes) __walk(n.consequent.nodes, fn);
  if (n.alternate) __visit(n.alternate, fn);
  if (n.body && n.body.nodes) __walk(n.body.nodes, fn);
  if (n.fallback && n.fallback.nodes) __walk(n.fallback.nodes, fn);
  if (n.pending && n.pending.nodes) __walk(n.pending.nodes, fn);
  if (n.then && n.then.nodes) __walk(n.then.nodes, fn);
  if (n.catch && n.catch.nodes) __walk(n.catch.nodes, fn);
}
"#;

/// Load custom rule files from glob patterns relative to `config_dir`.
pub fn load_custom_rules(
    patterns: &[String],
    config_dir: &Path,
) -> Result<Vec<Box<dyn Rule>>, CustomRuleError> {
    resolve_paths(patterns, config_dir)?
        .into_iter()
        .map(|path| match load_rule_file(&path) {
            Ok(rule) => {
                eprintln!(
                    "svelint: loaded custom rule \"{}\" from {}",
                    rule.name,
                    path.display()
                );
                Ok(Box::new(rule) as Box<dyn Rule>)
            }
            Err(source) => Err(CustomRuleError::Load {
                path,
                source: Box::new(source),
            }),
        })
        .collect()
}

fn load_rule_file(path: &Path) -> Result<ScriptRule, CustomRuleError> {
    let content = std::fs::read_to_string(path)?;

    // Transform module syntax into a plain var assignment boa can eval.
    let transformed = if content.contains("export default") {
        content.replacen("export default", "var __rule =", 1)
    } else if content.contains("module.exports") {
        format!(
            "var __rule = (function() {{\
               var module = {{ exports: {{}} }};\
               var exports = module.exports;\
               {content}\n\
               return module.exports;\
             }})()"
        )
    } else {
        return Err(CustomRuleError::NoExport);
    };

    // Rules live as long as the process, and `Rule::name` is `&'static str`.
    let name: &'static str = extract_rule_name(&transformed)?.leak();

    Ok(ScriptRule {
        name,
        source: transformed,
    })
}

/// Evaluate the rule source just enough to read its `name` property.
fn extract_rule_name(source: &str) -> Result<String, CustomRuleError> {
    let mut ctx = Context::default();
    let script = format!("{source}\nString(__rule.name)");
    let result = ctx.eval(Source::from_bytes(script.as_bytes()))?;
    let name = result.to_string(&mut ctx)?.to_std_string_escaped();
    if name.is_empty() || name == "undefined" {
        return Err(CustomRuleError::NoName);
    }
    Ok(name)
}

/// Resolve patterns like `"./rules/*.js"` into file paths. A file that a pattern
/// names directly doesn't have to exist, so that loading it reports the mistake.
fn resolve_paths(patterns: &[String], config_dir: &Path) -> Result<Vec<PathBuf>, CustomRuleError> {
    let mut paths = Vec::new();
    for pattern in patterns {
        let full = config_dir.join(pattern);
        let extension = full
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("*."));
        let (Some(extension), Some(directory)) = (extension, full.parent()) else {
            paths.push(full);
            continue;
        };
        let entries = std::fs::read_dir(directory).map_err(|source| CustomRuleError::Load {
            path: full.clone(),
            source: Box::new(source.into()),
        })?;
        for entry in entries {
            let path = entry?.path();
            if path.is_file() && path.extension().is_some_and(|e| e == extension) {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SvelintConfig;
    use crate::linter::{Linter, RuleOptions};

    fn write_rule(name: &str, source: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("svelint-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("rule.js"), source).unwrap();
        dir
    }

    fn load(name: &str, source: &str) -> Result<Vec<Box<dyn Rule>>, CustomRuleError> {
        let dir = write_rule(name, source);
        let rules = load_custom_rules(&["./*.js".into(), "./rule.js".into()], &dir);
        std::fs::remove_dir_all(dir).unwrap();
        rules
    }

    const RUN: &str = r#"run(ctx) {
        ctx.walk((node) => {
            if (node.type === "Element" && node.name === "div") {
                ctx.diagnosticWithFix(ctx.filePath, node.span, { span: node.span, replacement: "" });
            }
        });
    }"#;

    #[test]
    fn runs_javascript_rules() {
        for (name, export) in [("esm", "export default"), ("cjs", "module.exports =")] {
            let source = format!(r#"{export} {{ name: "custom/no-div", {RUN} }}; // done"#);
            let rules = load(name, &source).unwrap();
            assert_eq!(rules.len(), 1, "a file matched twice is one rule");

            let config = SvelintConfig::parse("{}").unwrap();
            let found = Linter::recommended().with_custom_rules(rules).lint(
                r#"a"b.svelte"#,
                "<p>a</p><div>b</div>",
                &RuleOptions::Project(&config),
            );
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].rule_name, "custom/no-div");
            assert_eq!(found[0].message, r#"a"b.svelte"#);
            assert_eq!(found[0].span, Span::new(8, 20));
            assert!(found[0].fix.is_some());
        }
    }

    #[test]
    fn reports_rules_that_do_not_load() {
        for (name, source) in [
            ("no-export", "const a = 1;"),
            ("no-name", "export default { run() {} };"),
            ("syntax", "export default { name: "),
        ] {
            let error = load(name, source).err().expect(name).to_string();
            assert!(error.contains("rule.js"), "{error}");
        }
        let missing = load_custom_rules(&["./missing.js".into()], Path::new("."));
        assert!(missing.is_err());
    }
}
