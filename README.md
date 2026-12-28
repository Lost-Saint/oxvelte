<p align="center">
  <img src="assets/svelint-icon.svg" alt="" width="76" height="76">
  <img src="assets/svelint-wordmark.svg" alt="svelint" width="257" height="76">
</p>

# svelint

A native Svelte linter written in Rust. It checks component templates, reactivity, and SvelteKit conventions, with rules ported from [eslint-plugin-svelte](https://github.com/sveltejs/eslint-plugin-svelte).

> **This codebase was written mainly with LLM assistance.**

## Install

### With Bun or npm

Install the prebuilt CLI as a development dependency:

```bash
bun add -d @lost-saint/svelint
# or
npm install -D @lost-saint/svelint
```

Use `bunx svelint lint src/`, `npx svelint lint src/`, or `svelint lint src/` in a package script.
The npm release includes custom rules and supports macOS (Intel and Apple Silicon), Linux with glibc 2.35 or newer (x64 and ARM64), and Windows x64.

### From GitHub

```bash
cargo install --git https://github.com/Lost-Saint/svelint.git
```

### From source

```bash
git clone https://github.com/Lost-Saint/svelint.git svelint
cd svelint
cargo build --release
```

The binary will be at `./target/release/svelint`.

## Using with oxlint (recommended setup)

The fastest way to lint a SvelteKit project is **oxlint + svelint** together. They handle different concerns with zero overlap:

| Tool | What it lints | File types |
|------|--------------|------------|
| [oxlint](https://oxc.rs/docs/guide/usage/linter) | General JS/TS rules (`no-unused-vars`, `no-console`, type checks, imports, etc.) | `.js`, `.ts`, `.svelte` (`<script>` blocks only) |
| **svelint** | Svelte-specific rules (`infinite-reactive-loop`, `no-at-html-tags`, template issues, etc.) | `.svelte` |

oxlint can lint the JavaScript/TypeScript inside `.svelte` `<script>` blocks, but it does not lint Svelte templates, styles, or Svelte-specific component semantics. svelint covers that Svelte-specific layer: reactive patterns, template structure, style-related checks, and component conventions.

### Quick setup

Once Svelint is available on npm, install both tools as development dependencies:

```bash
bun add -d oxlint @lost-saint/svelint
# or
npm install -D oxlint @lost-saint/svelint
```

Add a lint script to `package.json`:

```json
{
  "scripts": {
    "lint": "oxlint && svelint lint src/"
  }
}
```

That's it. Both tools work out of the box with zero config and sensible defaults.

### Agent-assisted migration

This repo also includes a `migrate-to-svelint` skill for the [skills](https://github.com/vercel-labs/skills) CLI. It guides agents through migrating from ESLint to the default `oxlint + svelint` stack, including custom-rule migration where possible.

Install the skill from this repository:

```bash
npx skills add Lost-Saint/svelint --skill migrate-to-svelint
```

For Codex:

```bash
npx skills add Lost-Saint/svelint --skill migrate-to-svelint -a codex -g
```

To inspect available skills before installing:

```bash
npx skills add Lost-Saint/svelint --list
```

Once the public skills registry indexes it, it can also be discovered with:

```bash
npx skills find svelint
```

### Replacing eslint-plugin-svelte + ESLint

If you're migrating from the ESLint setup (`eslint-plugin-svelte` + `@eslint/js` + `typescript-eslint`), here's how the tools map:

| ESLint stack | Replacement |
|-------------|-------------|
| `@eslint/js` (core JS rules) | `oxlint` |
| `typescript-eslint` | `oxlint --tsconfig` |
| `eslint-plugin-svelte` | **`svelint`** |
| `eslint-plugin-import` | `oxlint` (built-in `--import-plugin`) |

```bash
# Before (ESLint, ~3-10 seconds)
eslint src/

# After (oxlint + svelint, ~200-400ms)
oxlint && svelint lint src/
```

If you have an existing eslint-plugin-svelte config, svelint can convert it:

```bash
svelint migrate eslint.config.js --write
```

### Full SvelteKit example

For a typical SvelteKit project with TypeScript:

```json
{
  "scripts": {
    "lint": "oxlint --tsconfig tsconfig.json && svelint lint src/",
    "lint:fix": "oxlint --fix --tsconfig tsconfig.json && svelint lint --fix src/"
  },
  "devDependencies": {
    "oxlint": "^1.58.0"
  }
}
```

```bash
# optional: configure oxlint
# .oxlintrc.json
{
  "plugins": ["typescript", "import", "unicorn"],
  "rules": {
    "no-console": "warn"
  }
}

# optional: configure svelint
# svelint.config.json
{
  "rules": {
    "svelte/no-at-html-tags": "error"
  },
  "settings": {
    "svelte": {
      "kit": {
        "files": { "routes": "src/routes" }
      }
    }
  }
}
```

### CI integration

Both tools return non-zero exit codes on errors, so they work naturally in CI. Svelint also fails when a file can't be read or has a syntax error:

```yaml
# GitHub Actions
- run: npx oxlint --tsconfig tsconfig.json
- run: svelint lint src/
```

For JSON output (useful for custom reporters or IDE integration):

```bash
oxlint --format json
svelint lint --json src/
```

## Usage

```bash
svelint lint src/              # lint with recommended rules
svelint lint --json src/       # JSON output
svelint lint --quiet src/      # only show errors
svelint lint --fix src/        # auto-fix where supported
svelint lint --all-rules src/  # run every rule that isn't deprecated
svelint rules                  # list available rules
```

## Configuration

Create `svelint.config.json` in your project root:

```json
{
  "rules": {
    "svelte/no-at-html-tags": "error",
    "svelte/button-has-type": ["warn", { "button": false }],
    "svelte/no-inline-styles": "off"
  },
  "settings": {
    "svelte": {
      "kit": {
        "files": { "routes": "src/routes" }
      }
    }
  }
}
```

**Rules** use the same names and options as eslint-plugin-svelte. Severity can be `"off"`, `"warn"`, or `"error"` (or `0`, `1`, `2`). Options are passed as the second element of a tuple: `["error", { ...options }]`.

**Settings** configure framework-specific behavior. The `svelte.kit.files.routes` setting tells SvelteKit-aware rules where your route files live.

Without a config file, svelint runs the **recommended** ruleset (same as eslint-plugin-svelte's `flat/recommended`). A config file adds to it: turn on more rules with a severity, or turn recommended ones `"off"`. A config file that can't be parsed, or that has an invalid severity, is an error. Unknown rule names and keys give a warning.

Rules that depend on the Svelte version use the installed `svelte` package, or the version in your `package.json`.

## Custom rules

Project-specific conventions that don't belong in the shared ruleset — forbidden imports, naming schemes, required attributes — can be written in JavaScript and loaded via `customRules`:

```json
{
  "rules": { "custom/no-div-without-class": "error" },
  "customRules": ["./rules/*.js"]
}
```

```javascript
// ./rules/no-div-without-class.js
export default {
  name: "custom/no-div-without-class",
  run(ctx) {
    ctx.walk((node) => {
      if (node.type === "Element" && node.name === "div") {
        const hasClass = node.attributes.some(
          (a) => a.type === "NormalAttribute" && a.name === "class",
        );
        if (!hasClass) ctx.diagnostic("div must have a class attribute", node.span);
      }
    });
  },
};
```

Rules run in the embedded [Boa](https://boajs.dev/) JavaScript engine. The npm binaries include custom rules. For a Cargo install, enable the `custom-rules` feature with `--features custom-rules`.

Full reference — AST shape, `ctx` API, auto-fix, limitations — in [`docs/custom-rules.md`](docs/custom-rules.md).

## What's implemented

- **84 lint rules** ported to Rust, in sync with eslint-plugin-svelte **3.24.1**
- **Full Svelte 4 + Svelte 5** template parser, including Svelte 5.56 declaration tags (`{const x = ...}`)
- **Checked against upstream's own fixtures**: message, line, column and fix output. Known differences are listed in [`fixtures/parity-gaps.txt`](fixtures/parity-gaps.txt)
- **Parallel file processing** via rayon
- **eslint-disable** / **svelte-ignore** comment directives
- **Auto-fix** support for fixable rules (`--fix`)

### Intentionally excluded rules

A few eslint-plugin-svelte rules are **not** implemented by design:

- **`valid-compile`** — this rule *is* the Svelte compiler. Running it in a linter means invoking the full compiler on every file, which defeats the purpose of a fast native tool. Svelte already reports these errors at build time.
- **`no-unused-svelte-ignore`** — requires the Svelte compiler to know which diagnostics were actually suppressed. Again, Svelte itself warns about this at build time.
- **`indent`** — a formatting rule, not a lint rule. eslint-plugin-svelte itself marks it `recommended: false` with `conflictWithPrettier: true`. oxc tracks ESLint's `indent` as [🚫 *Not intending to implement*](https://github.com/oxc-project/oxc/issues/479) (*"Deprecated stylistic rule, can be used via the stylistic eslint plugin as a JS Plugin if necessary"*), and `@typescript-eslint/indent` is [likewise deprecated upstream](https://github.com/oxc-project/oxc/issues/503). Layout belongs in a formatter — use Prettier or `oxfmt`; don't re-encode it as lint diagnostics.

These rules add latency with zero incremental value — your build step (or formatter) already catches them.

## Benchmark

This recording compares linting 1,603 Svelte files in shadcn-svelte with Svelint and eslint-plugin-svelte.

<p align="center">
  <img src="assets/compare.gif" alt="Side-by-side recording of Svelint and eslint-plugin-svelte linting shadcn-svelte" width="900">
</p>

## Project structure

```
src/                    all Rust code
  main.rs               CLI entry point
  parser/               Svelte template parser
  linter/rules/         lint rules (one file per rule)
  ast.rs                Svelte AST types
Cargo.toml              dependencies
README.md               you are here
```

## Contributing

For user-visible changes, run `bun install --cwd npm` and `bun run --cwd npm changeset`, then include the generated note in your PR. See [the release guide](docs/releasing.md) for the release and npm setup.

## License

MIT
