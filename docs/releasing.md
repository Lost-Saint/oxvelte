# Releasing Svelint

## Add a changeset

Run `bun install --cwd npm` followed by `bun run --cwd npm changeset` for a user-visible change. Choose the bump and describe what users will see. Call out changes to defaults, config, or diagnostics that can affect existing CI. Commit the generated Markdown file with the change.

The [Changesets workflow](../.github/workflows/changesets.yml) opens or updates a release PR on main. It applies the pending changesets, updates [the changelog](../npm/CHANGELOG.md), and synchronizes `Cargo.toml`, `Cargo.lock`, and `npm/bun.lock` with the version in `npm/package.json`. Enable **Allow GitHub Actions to create and approve pull requests** under the repository’s Actions settings so the workflow can open the PR. If GitHub asks for approval to run CI on the bot’s PR, approve the run before merging.

## Publish a release

Merge the release PR, then run **npm release** from main with **Publish to npm and create the GitHub release** checked. A publish run builds the commit that introduced the current version. Run it with the box unchecked to build and test the selected ref without publishing. The workflow tests the packages with both Bun and npm and publishes the five native packages before `svelint`. It creates the matching GitHub release with changelog notes and standalone archives.

If publishing fails partway through, rerun the failed jobs in the same workflow run. The publisher checks the existing registry integrity, reuses exact matches, and stops if a package version already exists with different contents.

## Set up the first npm release

1. Create or claim the `@svelint` npm scope. Merge the first release PR and run **npm release** from main with publishing unchecked.
2. Download and extract all five workflow artifacts into `dist/artifacts`, keeping the artifact names as subdirectories (for example, `dist/artifacts/linux-x64/`). Check out the exact commit used to build them. With an authenticated npm CLI and publish access to the scope and the unscoped `svelint` name, run `node scripts/publish-npm-release.mjs dist/artifacts`. This publishes the initial packages so their npm settings are available.
3. On npm, configure a [GitHub Actions trusted publisher](https://docs.npmjs.com/trusted-publishers/) on `svelint` and each of the five `@svelint/cli-*` packages. Use this repository and the workflow filename `npm-release.yml`. Enable direct publishing. Future releases use the workflow’s OIDC identity.
4. Create the initial GitHub release from the same commit, using the matching changelog entry and the tested `.tar.gz` archives. Future workflow publications create this release automatically.

Bun manages contributor dependencies and Changesets. CI uses the official npm CLI for registry publishing and OIDC authentication.
