//! End-to-end checks of the `svelint` binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Project(PathBuf);

impl Project {
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Self(dir)
    }

    fn lint(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_svelint"))
            .arg("lint")
            .args(args)
            .arg(&self.0)
            .output()
            .unwrap()
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.0.join(file)).unwrap()
    }
}

fn rules(output: &Output) -> Vec<String> {
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json.as_array()
        .unwrap()
        .iter()
        .map(|d| d["rule"].as_str().unwrap().to_string())
        .collect()
}

const BUTTON: &str = "<button>hi</button>\n";

#[test]
fn config_enables_rules_outside_the_recommended_set() {
    let config = r#"{ "rules": { "svelte/button-has-type": "error" } }"#;
    let with_config = Project::new(
        "config-on",
        &[("A.svelte", BUTTON), ("svelint.config.json", config)],
    );
    let output = with_config.lint(&["--json"]);
    assert_eq!(rules(&output), ["svelte/button-has-type"]);
    assert_eq!(output.status.code(), Some(1));

    let empty = [("A.svelte", BUTTON), ("svelint.config.json", "{}")];
    let output = Project::new("config-empty", &empty).lint(&["--json"]);
    assert!(rules(&output).is_empty());
}

#[test]
fn broken_config_is_an_error() {
    let project = Project::new(
        "config-broken",
        &[
            ("A.svelte", BUTTON),
            ("svelint.config.json", "{ \"rules\": "),
        ],
    );
    let output = project.lint(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("svelint.config.json"));
}

#[test]
fn all_rules_skips_deprecated_rules_unless_configured() {
    let slot = "<script>\n\tconst x = foo();\n</script>\n\n<slot name={x} />\n";
    let deprecated = "svelte/no-dynamic-slot-name".to_string();

    let project = Project::new(
        "deprecated-default",
        &[("A.svelte", slot), ("svelint.config.json", "{}")],
    );
    assert!(!rules(&project.lint(&["--json", "--all-rules"])).contains(&deprecated));

    let config = r#"{ "rules": { "svelte/no-dynamic-slot-name": "warn" } }"#;
    let project = Project::new(
        "deprecated-on",
        &[("A.svelte", slot), ("svelint.config.json", config)],
    );
    assert!(rules(&project.lint(&["--json", "--all-rules"])).contains(&deprecated));
}

#[test]
fn fix_rewrites_files_and_only_reports_what_is_left() {
    let before = "<script>\n\tlet a = 1;\n</script>\n\n<p>{ a }</p>\n<Foo a={a} />\n{@html a}\n";
    let after = "<script>\n\tconst a = 1;\n</script>\n\n<p>{a}</p>\n<Foo {a} />\n{@html a}\n";
    let project = Project::new(
        "fix",
        &[("A.svelte", before), ("svelint.config.json", "{}")],
    );

    project.lint(&["--all-rules"]);
    assert_eq!(project.read("A.svelte"), before, "no writes without --fix");

    let output = project.lint(&["--all-rules", "--fix", "--json"]);
    assert_eq!(project.read("A.svelte"), after);
    assert_eq!(rules(&output), ["svelte/no-at-html-tags"]);
}

/// Lint `source` with only `rule` reported.
fn lint_with(name: &str, rule: &str, source: &str) -> Vec<serde_json::Value> {
    let output = Project::new(name, &[("A.svelte", source)]).lint(&["--json", "--all-rules"]);
    let json: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    json.into_iter().filter(|d| d["rule"] == rule).collect()
}

#[test]
fn columns_are_utf16_code_units() {
    let source = "💥 {@html x}\n";
    let found = lint_with("utf16", "svelte/no-at-html-tags", source);
    assert_eq!(found[0]["column"], 4);
}

#[test]
fn directive_comments_suppress_rules() {
    let rule = "svelte/no-at-html-tags";
    for (name, source) in [
        (
            "next-line",
            "<!-- eslint-disable-next-line svelte/no-at-html-tags -- trusted -->\n{@html x}\n",
        ),
        (
            "svelint-next-line",
            "<!-- svelint-disable-next-line svelte/no-at-html-tags -->\n{@html x}\n",
        ),
        (
            "described",
            "<!-- eslint-disable-next-line -- trusted input -->\n{@html x}\n",
        ),
        (
            "config",
            "<script>\n/* eslint svelte/no-at-html-tags: \"off\" */\n</script>\n{@html x}\n",
        ),
    ] {
        assert!(lint_with(name, rule, source).is_empty(), "{source}");
    }
    let other = "<!-- eslint-disable-next-line html-tags -->\n{@html x}\n";
    assert_eq!(lint_with("other-rule", rule, other).len(), 1);
}

#[test]
fn class_directive_names_keep_tailwind_syntax() {
    let source = "<p class:w-[10px]={a} class:!p-0={b}></p>\n";
    let messages: Vec<_> = lint_with("tailwind", "svelte/no-unused-class-name", source)
        .iter()
        .map(|d| d["message"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        messages,
        [r#"Unused class "w-[10px]"."#, r#"Unused class "!p-0"."#]
    );
}

#[test]
fn prefer_const_sees_writes_anywhere_in_the_template() {
    let rule = "svelte/prefer-const";
    for (name, template) in [
        ("spread", "<form {...enhance(() => { a = 2; })}></form>"),
        ("const-tag", "{#if true}{@const b = (a = 2)}{b}{/if}"),
    ] {
        let source = format!("<script>\nlet a = 1;\n</script>\n{template}{{a}}\n");
        assert!(lint_with(name, rule, &source).is_empty(), "{source}");
    }
    let source =
        "<script>\nfunction f(xs) { for (let x of xs) g(x); let y; y = 1; return y; }\n</script>\n";
    assert_eq!(lint_with("prefer-const-deferred", rule, source).len(), 2);
}

#[test]
fn unresolvable_svelte_version_does_not_turn_rules_off() {
    let source = "<script>\nconst a = $derived.by(() => b);\n</script>\n";
    for (name, version, expected) in [
        ("catalog", "catalog:", 1),
        ("svelte-5", "^5.0.0", 1),
        ("svelte-4", "^4.0.0", 0),
    ] {
        let package = format!(r#"{{ "devDependencies": {{ "svelte": "{version}" }} }}"#);
        let project = Project::new(name, &[("A.svelte", source), ("package.json", &package)]);
        let found = rules(&project.lint(&["--json", "--all-rules"]));
        let count = found
            .iter()
            .filter(|rule| *rule == "svelte/prefer-derived-over-derived-by")
            .count();
        assert_eq!(count, expected, "{version}");
    }
}

#[test]
fn script_positions_survive_generics_with_angle_brackets() {
    let source =
        "<script lang=\"ts\" generics=\"T extends Array<string>\">\n  $inspect(a);\n</script>\n";
    let found = lint_with("generics", "svelte/no-inspect", source);
    assert_eq!(
        (&found[0]["line"], &found[0]["column"]),
        (&2.into(), &3.into())
    );
}

#[test]
fn event_attributes_only_accept_stores_in_svelte_5() {
    let source = include_str!(
        "../fixtures/linter/require-store-reactive-access/invalid/ts/ts-callable-store02-input.svelte"
    );
    for (version, expected) in [("^4.0.0", 2), ("^5.0.0", 0)] {
        let package = format!(r#"{{ "devDependencies": {{ "svelte": "{version}" }} }}"#);
        let project = Project::new(
            &format!("event-stores-{expected}"),
            &[("A.svelte", source), ("package.json", &package)],
        );
        let output = project.lint(&["--json", "--all-rules"]);
        let reports = rules(&output)
            .into_iter()
            .filter(|rule| rule == "svelte/require-store-reactive-access")
            .count();
        assert_eq!(reports, expected, "svelte {version}");
    }
}

#[test]
fn svelte_version_is_found_above_the_current_directory() {
    let source = "<script>\nconst a = $derived.by(() => b);\n</script>\n";
    let package = r#"{ "devDependencies": { "svelte": "^4.0.0" } }"#;
    let project = Project::new("monorepo", &[("package.json", package)]);
    let app = project.0.join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("A.svelte"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_svelint"))
        .args(["lint", "--json", "--all-rules", "A.svelte"])
        .current_dir(&app)
        .output()
        .unwrap();
    let found = rules(&output);
    assert!(!found.contains(&"svelte/prefer-derived-over-derived-by".to_string()));
}

#[test]
fn lib_imports_resolve_from_inside_the_project() {
    let source = "<script lang=\"ts\">\nimport { count } from '$lib/stores';\n</script>\n{count}\n";
    let project = Project::new("lib-alias", &[]);
    let (lib, routes) = (project.0.join("src/lib"), project.0.join("src/routes"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&routes).unwrap();
    let store = "import { writable } from 'svelte/store';\nexport const count = writable(0);\n";
    std::fs::write(lib.join("stores.ts"), store).unwrap();
    std::fs::write(routes.join("A.svelte"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_svelint"))
        .args(["lint", "--json", "--all-rules", "A.svelte"])
        .current_dir(&routes)
        .output()
        .unwrap();
    let found = rules(&output);
    assert!(found.contains(&"svelte/require-store-reactive-access".to_string()));
}

#[test]
fn arrow_bodies_are_not_statements() {
    let source = "<script>\nconst f = () => store.subscribe(g);\nstore.subscribe(g);\n</script>\n";
    let found = lint_with("arrow-body", "svelte/no-ignored-unsubscribe", source);
    let lines: Vec<_> = found.iter().map(|d| d["line"].as_u64().unwrap()).collect();
    assert_eq!(lines, [3]);
}

const KIT_PROJECT: &str = r##"{
    "devDependencies": { "@sveltejs/kit": "^3.0.0" },
    "imports": { "#lib/*": "./*" }
}"##;

const PATHS: &str = "\
import { resolve } from '$app/paths';
import type { ResolvedPathname } from '$app/types';
export function story(slug: string) { return resolve('/[slug]', { slug }); }
export const raw = (slug: string) => `/${slug}`;
export function clean(value: string): ResolvedPathname;
export function clean(value: string, fallback: ''): ResolvedPathname | '';
export function clean(value: string, fallback: ResolvedPathname | '' = '/') { return fallback; }
export type Prompt = { signedIn: true } | { signedIn: false; href: ResolvedPathname };
export type RawPrompt = { signedIn: true } | { signedIn: false; href: string };
";

/// The lines where links in `component` lack a `resolve()`.
fn unresolved_links(name: &str, component: &str) -> Vec<u64> {
    let project = Project::new(
        name,
        &[
            ("package.json", KIT_PROJECT),
            ("paths.ts", PATHS),
            ("A.svelte", component),
        ],
    );
    let output = project.lint(&["--json"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json.as_array()
        .unwrap()
        .iter()
        .filter(|d| d["rule"] == "svelte/no-navigation-without-resolve")
        .map(|d| d["line"].as_u64().unwrap())
        .collect()
}

#[test]
fn resolved_links_are_recognized_through_types() {
    let component = "\
<script lang=\"ts\">
import { goto } from '$app/navigation';
import { resolve } from '$app/paths';
import type { ResolvedPathname } from '$app/types';
import { clean, story, type Prompt } from '#lib/paths.js';
interface Props { name?: string; prompt: Prompt; hrefFor?: ((page: number) => ResolvedPathname) | undefined }
let { name, prompt, hrefFor }: Props = $props();
let user = $derived(name ? resolve('/[slug]', { slug: name }) : undefined);
let home = $derived(name ? resolve('/about') : '/');
let by = $derived.by(() => { if (name) return resolve('/a'); return resolve('/b'); });
function local(page: number) { if (page) { return resolve('/a'); } else { return story('x'); } }
goto(local(1));
goto(clean('x'));
</script>
<a href={user}>x</a>
<a href={home}>x</a>
<a href={by}>x</a>
<a href={story('x')}>x</a>
{#if hrefFor}<a href={hrefFor(1)}>x</a>{/if}
{#if !prompt.signedIn}<a href={prompt.href}>x</a>{/if}
";
    assert!(unresolved_links("links-resolved", component).is_empty());
}

#[test]
fn unresolved_links_are_reported_through_types() {
    let component = "\
<script lang=\"ts\">
import { goto } from '$app/navigation';
import { resolve } from '$app/paths';
import { clean, raw, type RawPrompt } from '#lib/paths.js';
let { name, prompt }: { name?: string; prompt: RawPrompt } = $props();
let root = $derived('/');
function mixed() { if (name) return resolve('/a'); return raw('b'); }
function maybe() { if (name) return resolve('/a'); }
function inner() { const f = () => { return resolve('/a'); }; return String(f()); }
async function later() { return resolve('/a'); }
goto(maybe());
</script>
<a href={root}>x</a>
<a href={mixed()}>x</a>
<a href={inner()}>x</a>
<a href={later()}>x</a>
<a href={raw('x')}>x</a>
<a href={clean('x', '')}>x</a>
{#if !prompt.signedIn}<a href={prompt.href}>x</a>{/if}
<a href={maybe()}>nullish links are fine</a>
";
    let lines = unresolved_links("links-unresolved", component);
    assert_eq!(lines, [11, 13, 14, 15, 16, 17, 18, 19]);
}

#[test]
fn links_follow_getters_switches_and_null() {
    let component = "\
<script lang=\"ts\">
import { goto } from '$app/navigation';
import { resolve } from '$app/paths';
import type { ResolvedPathname } from '$app/types';
let { kind, some = resolve('/a'), none = resolve('/a') }: { kind: string; some?: ResolvedPathname; none: ResolvedPathname | null } = $props();
const links = { get href() { return resolve('/a'); } };
function all() { switch (kind) { case 'a': case 'b': return resolve('/a'); default: return resolve('/b'); } }
function few() { switch (kind) { case 'a': break; default: return resolve('/b'); } }
let empty = $state<ResolvedPathname>();
goto(some);
goto(links.href);
goto(all());
goto(none);
goto(few());
goto(empty);
</script>
";
    assert_eq!(unresolved_links("links-edge", component), [13, 14, 15]);
}

#[test]
fn long_chains_of_branches_are_fast() {
    let mut script = String::from("let { c }: { c: boolean } = $props();\n");
    script += "const a0 = resolve('/a');\nfunction f0() { return a0; }\n";
    for i in 1..60 {
        let last = i - 1;
        script += &format!("const a{i} = c ? a{last} : a{last};\n");
        script += &format!("function f{i}() {{ if (c) return f{last}(); return f{last}(); }}\n");
    }
    let component = format!(
        "<script lang=\"ts\">\nimport {{ resolve }} from '$app/paths';\n{script}let both = $derived(c ? a59 : f59());\n</script>\n<a href={{both}}>x</a>\n"
    );
    assert!(unresolved_links("links-chain", &component).is_empty());
}

#[test]
fn stores_returned_by_functions_are_stores() {
    let source = "<script lang=\"ts\">\nimport { makeCount } from './stores';\nconst count = makeCount();\n</script>\n{count}\n";
    let stores = "import { writable } from 'svelte/store';\nexport function makeCount() {\n\treturn writable(0);\n}\n";
    let project = Project::new(
        "store-factory",
        &[("stores.ts", stores), ("A.svelte", source)],
    );
    let found = rules(&project.lint(&["--json"]));
    assert_eq!(found, ["svelte/require-store-reactive-access"]);
}

#[test]
fn nested_script_and_style_tags_are_allowed() {
    let source =
        "{#if a}\n<script src=\"/ads.js\"></script>\n<style>p { color: red }</style>\n{/if}\n";
    assert!(lint_with("nested-tags", "svelte/system", source).is_empty());
}

#[test]
fn prop_types_are_followed_through_local_aliases() {
    let types = "import type { HTMLAttributes } from 'svelte/elements';\nexport interface Props extends HTMLAttributes<HTMLElement> { close: () => void; unused: string }\n";
    for source in ["$lib/types", "$lib/types.js", "#lib/types"] {
        let component = format!(
            "<script lang=\"ts\">\nimport type {{ Props }} from '{source}';\nlet {{ close }}: Props = $props();\n</script>\n<p>{{close}}</p>\n"
        );
        let project = Project::new(
            "prop-alias",
            &[
                (
                    "package.json",
                    r##"{ "imports": { "#lib/*": "./src/lib/*" } }"##,
                ),
                ("src/lib/types.ts", types),
                ("src/routes/A.svelte", &component),
                (
                    "svelint.config.json",
                    r#"{ "rules": { "svelte/require-event-prefix": "error" } }"#,
                ),
            ],
        );
        let found = rules(&project.lint(&["--json"]));
        assert!(
            found
                .iter()
                .any(|rule| rule == "svelte/require-event-prefix"),
            "{source}: {found:?}"
        );
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn directives_are_found_after_a_url() {
    let source = "<script>\n\tlet a = $state(1);\n\t$inspect(a, 'http://x'); // eslint-disable-line svelte/no-inspect\n\t$inspect(a, 'http://x');\n</script>\n";
    let found = lint_with("directive-url", "svelte/no-inspect", source);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["line"], 4);
}

#[test]
fn directive_positions_survive_windows_line_endings() {
    let source = "<p>1</p>\n<p>2</p>\n<p>3</p>\n<!-- svelte-ignore no-at-html-tags -->\n<p>4</p>\n";
    let rule = "svelte/no-unused-svelte-ignore";
    let unix = lint_with("ignore-lf", rule, source);
    let windows = lint_with("ignore-crlf", rule, &source.replace('\n', "\r\n"));
    for found in [unix, windows] {
        assert_eq!(found.len(), 1);
        assert_eq!(
            (&found[0]["line"], &found[0]["column"]),
            (&4.into(), &1.into())
        );
    }
}

#[test]
fn quiet_shows_errors_and_hides_warnings() {
    let config =
        r#"{ "rules": { "svelte/button-has-type": "error", "svelte/no-at-html-tags": "warn" } }"#;
    let project = Project::new(
        "quiet",
        &[
            ("A.svelte", "<button>hi</button>\n{@html x}\n"),
            ("svelint.config.json", config),
        ],
    );
    let text = stderr(&project.lint(&["--quiet"]));
    assert!(text.contains("svelte/button-has-type"), "{text}");
    assert!(!text.contains("svelte/no-at-html-tags"), "{text}");
    assert!(text.contains("1 error(s) and 1 warning(s)"), "{text}");
    assert_eq!(
        rules(&project.lint(&["--quiet", "--json"])),
        ["svelte/button-has-type"]
    );
}

#[test]
fn files_that_cannot_be_linted_fail_the_run() {
    let project = Project::new("unreadable", &[("A.svelte", "<p>fine</p>\n")]);
    assert_eq!(project.lint(&[]).status.code(), Some(0));

    let missing = project.0.join("missing.svelte");
    let output = project.lint(&[missing.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("missing.svelte"));

    std::fs::write(project.0.join("B.svelte"), b"\xff\xfe").unwrap();
    let output = project.lint(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("B.svelte"));
}

#[test]
fn syntax_errors_are_reported_at_their_position() {
    for (name, source, line, column) in [
        ("unclosed-block", "<p>a</p>\n{#if x}<b>c</b>\n", 2, 1),
        ("unclosed-element", "<p>a</p>\n  <div>\n", 2, 3),
        ("stray-close", "<p>a</p>\n</div>\n", 2, 1),
        ("script", "<script>\n\tlet a = ;\n</script>\n", 2, 10),
        (
            "typescript",
            "<script lang=\"ts\">\n\tlet a: = 1;\n</script>\n",
            2,
            9,
        ),
    ] {
        let project = Project::new(&format!("syntax-{name}"), &[("A.svelte", source)]);
        let output = project.lint(&["--json", "--fix", "--all-rules"]);
        assert_eq!(output.status.code(), Some(1), "{name}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
        assert_eq!(json[0]["rule"], "syntax-error");
        assert_eq!(
            (&json[0]["line"], &json[0]["column"]),
            (&line.into(), &column.into()),
            "{json}"
        );
        assert_eq!(project.read("A.svelte"), source, "nothing is fixed");
    }
}

#[test]
fn doctype_is_not_an_unclosed_element() {
    let project = Project::new("doctype", &[("A.svelte", "<!DOCTYPE html>\n<p>a</p>\n")]);
    assert_eq!(project.lint(&[]).status.code(), Some(0));
}

#[test]
fn other_script_languages_are_not_syntax_errors() {
    let source = "<script lang=\"coffee\">\nx = -> 1\n</script>\n";
    let project = Project::new(
        "coffee",
        &[("A.svelte", source), ("b.js", "let a = <p/>;\n")],
    );
    assert_eq!(project.lint(&[]).status.code(), Some(0));
}

#[test]
fn config_mistakes_are_pointed_out() {
    let severity = r#"{ "rules": { "svelte/button-has-type": "wran" } }"#;
    let project = Project::new(
        "config-mistakes",
        &[("A.svelte", BUTTON), ("svelint.config.json", severity)],
    );
    let output = project.lint(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("wran"));

    let names = r#"{ "rulez": {}, "rules": { "svelte/buton": "error" } }"#;
    std::fs::write(project.0.join("svelint.config.json"), names).unwrap();
    let output = project.lint(&[]);
    assert_eq!(output.status.code(), Some(0));
    assert!(stderr(&output).contains("`rulez`"));
    assert!(stderr(&output).contains("`svelte/buton`"));
}

#[test]
fn configs_with_the_old_file_name_are_pointed_out() {
    let config = r#"{ "rules": { "svelte/button-has-type": "error" } }"#;
    let project = Project::new(
        "config-old-name",
        &[("A.svelte", BUTTON), ("oxvelte.config.json", config)],
    );
    let output = project.lint(&[]);
    assert_eq!(output.status.code(), Some(0));
    assert!(stderr(&output).contains("oxvelte.config.json: rename it to svelint.config.json"));

    // Asking for it by name, or renaming it, is fine.
    let path = project.0.join("oxvelte.config.json");
    let output = project.lint(&["--config", path.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!stderr(&output).contains("rename"));
    std::fs::rename(path, project.0.join("svelint.config.json")).unwrap();
    let output = project.lint(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!stderr(&output).contains("rename"));
}

#[test]
fn custom_rules_are_never_silently_ignored() {
    let config = r#"{ "customRules": ["./missing.js"] }"#;
    let project = Project::new(
        "custom-rules",
        &[("A.svelte", BUTTON), ("svelint.config.json", config)],
    );
    let output = project.lint(&[]);
    if cfg!(feature = "custom-rules") {
        assert_eq!(output.status.code(), Some(1));
        assert!(stderr(&output).contains("missing.js"));
    } else {
        assert!(stderr(&output).contains("customRules"));
    }
}

#[test]
fn migrate_suggests_a_command_that_exists() {
    let project = Project::new(
        "migrate",
        &[("eslint.config.js", "'svelte/no-at-html-tags': 'error',\n")],
    );
    let output = Command::new(env!("CARGO_BIN_EXE_svelint"))
        .arg("migrate")
        .arg(project.0.join("eslint.config.js"))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(stderr(&output).contains("svelint migrate "));
    assert!(String::from_utf8_lossy(&output.stdout).contains("svelte/no-at-html-tags"));
}

#[test]
fn unknown_ast_formats_are_rejected() {
    let project = Project::new("ast-format", &[("A.svelte", BUTTON)]);
    let output = Command::new(env!("CARGO_BIN_EXE_svelint"))
        .args(["parse", "--format", "modrn"])
        .arg(project.0.join("A.svelte"))
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn trailing_spaces_are_fixed_in_windows_files() {
    let config = r#"{ "rules": { "svelte/no-trailing-spaces": "error" } }"#;
    let source = "<p>1</p>\r\n<p>2</p>\r\n<p>3</p>\r\n<p>4</p>  \r\n<p>5</p>\r\n";
    let project = Project::new(
        "crlf-fix",
        &[("A.svelte", source), ("svelint.config.json", config)],
    );
    let output = project.lint(&["--fix"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(project.read("A.svelte"), source.replace("  \r", "\r"));
}

/// The syntax error in a one-line component, as its column.
fn syntax_error_column(name: &str, source: &str) -> Option<u64> {
    let output = Project::new(name, &[("A.svelte", source)]).lint(&["--json"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json.as_array()
        .unwrap()
        .iter()
        .find(|d| d["rule"] == "syntax-error")
        .map(|d| d["column"].as_u64().unwrap())
}

#[test]
fn broken_template_expressions_are_syntax_errors() {
    // `^` marks where the error is.
    for (i, marked) in [
        "<p>{a +^}</p>",
        "<p>{a ^b}</p>",
        "<p>{a^); (b}</p>",
        "<p>^{'a}</p>",
        "<p>^{a</p>",
        "{@html a.^}",
        "{@render a(^}",
        "{#if a}{@const b = ^}{b}{/if}",
        "{#if a ==^}b{/if}",
        "{#if a}b{:else if c ==^}d{/if}",
        "{#if a}b{:else}{c.^}{/if}",
        "{#each a.^ as b}{b}{/each}",
        "{#each a as { b ^c }}{b}{/each}",
        "{#each a as b (b.^)}{b}{/each}",
        "{#await a.^}b{:then c}{c}{/await}",
        "{#await a}b{:then { c ^d }}{c}{/await}",
        "{#key a.^}b{/key}",
        "{#snippet a(b ^c)}{b}{/snippet}",
        "<a href={b.^}>c</a>",
        "<a href=\"x{b.^}\">c</a>",
        "<a on:click={b.^}>c</a>",
        "<a {...b.^}>c</a>",
        "<a { ...b.^}>c</a>",
        "<a {@attach b.^}>c</a>",
    ]
    .into_iter()
    .enumerate()
    {
        let column = marked.find('^').unwrap() as u64 + 1;
        let found = syntax_error_column(&format!("broken-{i}"), &marked.replace('^', ""));
        assert_eq!(found, Some(column), "{marked}");
    }
}

#[test]
fn expression_errors_only_mention_code_in_the_file() {
    for (i, source) in ["{#if (a}b{/if}", "{#if a}{@const b = (c}{b}{/if}"]
        .into_iter()
        .enumerate()
    {
        let project = Project::new(&format!("unclosed-{i}"), &[("A.svelte", source)]);
        let output = stderr(&project.lint(&[]));
        assert!(
            output.contains("Expected `,` or `)` but found the end of the expression"),
            "{output}"
        );
    }
}

#[test]
fn valid_template_expressions_are_not_syntax_errors() {
    for (i, source) in [
        "<p>{a // why\n}</p>",
        "<p>{/* why */}</p>",
        "<p>{/* why */ a}</p>",
        "<p>{a, b}</p>",
        "<p>{{ a: 1 }.a}</p>",
        "<p>{a as string}{a!}{a satisfies B}{<C>a}</p>",
        "<p>{await a}</p>",
        "<p>{`${a ? `{` : '}'}`}{a(/[}]/)}</p>",
        "{#each a as { b, c: [d], ...e }, i (b)}{b}{/each}",
        "{#each a as { b = 1 } (b)}{b}{/each}",
        "{#each a as B[] as c}{c}{/each}",
        "{#each { length: 3 }, i}{i}{/each}",
        "{#each a as b // why\n}{b}{/each}",
        "{#await a then { b, ...c }}{b}{:catch { message }}{message}{/await}",
        "{#await a}{:then}b{:catch}c{/await}",
        "{#if a}b{:else if c}d{:else}e{/if}",
        "{#if a}{@const { b, c } = a}{@const d: number = 1}{b}{/if}",
        "{#snippet a(b: string, { c = 1 }: D = {}, e?: F)}{b}{/snippet}{@render a?.(b)}",
        "{#snippet a<T extends B>(b: T)}{b}{/snippet}",
        "{const a = 1}{let b = $state(a)}{b}",
        "<input bind:value={() => a, (v) => (a = v)} />",
        "<a { ...b } {  c }>e</a>",
        "<a style:color={b} class:c={d} on:click={() => { e; }} use:f={{ g: 1 }}>h</a>",
        "<a class=\"b {c} d{e}\" title='{f}' href=/{g}>h</a>",
        "<A let:b={{ c }}>{c}</A>",
        "<textarea>{a}</textarea>",
    ]
    .into_iter()
    .enumerate()
    {
        let found = syntax_error_column(&format!("valid-{i}"), source);
        assert_eq!(found, None, "{source}");
    }
}

#[test]
fn spreads_may_have_space_before_the_dots() {
    let source = "<button { ...a }>b</button>\n";
    assert!(lint_with("spread", "svelte/button-has-type", source).is_empty());
}
