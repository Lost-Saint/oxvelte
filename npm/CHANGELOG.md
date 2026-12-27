# Changelog

## 0.4.0

### Minor Changes

- 6ed1977: Rename the CLI from `oxvelte` to `svelint` and add npm installation with prebuilt binaries. Rename `oxvelte.config.json` to `svelint.config.json` (svelint warns when it finds the old name) and `oxvelte-disable` comments to `svelint-disable`. `eslint-disable` and `oxlint-disable` comments work as before.
- Report syntax errors in scripts and template expressions, with their position. Files that can't be linted, custom rules that don't load, and invalid severities now fail the run, and unknown rules and config keys give a warning. This can make a CI run that used to pass fail.

### Patch Changes

- Fix `--fix` for `svelte/no-trailing-spaces` deleting the wrong characters in files with Windows line endings. Parse `{ ...attrs }` as a spread, `{#each a as B[] as c}`, and expressions that end in a `//` comment.
