# Contribute to Grelot

A reproducible example, a clearer installation step or a focused patch can all help. Read the [code of conduct](CODE_OF_CONDUCT.md) before participating.

## Start with a problem

[Search existing issues](https://github.com/thamin-i/grelot/issues) or [choose an issue form](https://github.com/thamin-i/grelot/issues/new/choose).
You can [suggest a wiki correction](https://github.com/thamin-i/grelot/issues/new?template=03-documentation.yml) without building Grelot. Include the page URL and the first step that was unclear.

Use invented notification text in reports, tests and screenshots. Remove private paths, usernames and lock tokens. Keep Pending databases private. For suspected vulnerabilities, [contact the maintainer privately](SECURITY.md).

## Send a change

1. Follow the [contribution guide](https://github.com/thamin-i/grelot/wiki/Contributing) to fork Grelot and create a branch from `main`. Choose a [native build](https://github.com/thamin-i/grelot/wiki/Build-from-source) or the [Docker test environment](https://github.com/thamin-i/grelot/wiki/Testing-and-packaging).
2. Keep the patch focused. For a bug, reproduce it first and add a regression test when practical. Update affected examples, help or guides.
3. Check what changed. For documentation, verify the links and commands you edited. For code, run the [relevant checks](https://github.com/thamin-i/grelot/wiki/Testing-and-packaging#fast-local-checks). For desktop behavior, describe the session and what you observed.
4. Review `git diff --cached` and run `git diff --cached --check` before committing. Keep generated files, logs and local state out of the patch.
5. [Open a pull request](https://github.com/thamin-i/grelot/compare) against `main`. Explain the result, tests run and any gaps. Mention affected distributions, compatibility changes and the reason for any new dependency.

You can submit a patch even if you only have one distribution available. Leave unrelated checks out of the pull request. Grelot uses the [Beerware license](LICENSE).

## Read the CI results

[Grelot CI](https://github.com/thamin-i/grelot/actions/workflows/ci.yml) runs on pull requests into `main`, pushes to `main`, Mondays at 04:17 UTC and manual requests. The two Linux jobs run in parallel. The final **Grelot CI** check requires both distributions to pass with matching dependency, variant and probe inventories. On pull requests it also requires dependency review, which rejects new high or critical vulnerabilities across all dependency scopes.

For failures, open the distribution summary. Reproduce the full run with `scripts/validate` after [preparing Docker](https://github.com/thamin-i/grelot/wiki/Testing-and-packaging#prepare-docker). To repeat one job, run `scripts/validate debian "$(mktemp -d)"` or substitute `ubuntu`. Keep raw logs and XML local. GitHub retains the sanitized reports and inventory checksums for seven days.

## Review dependency changes

Dependabot checks the Cargo workspace and GitHub Actions monthly and proposes related updates in small groups. Review breaking upgrades separately. Assess security advisories immediately, including those affecting transitive dependencies.

Every change needs human review. Check the manifest and lockfile diff, enabled features, licenses and minimum Rust version. Verify locked builds and tests on Debian 13 and Ubuntu 26.04 LTS, including Rust 1.85.1, before merging. See [testing and packaging](https://github.com/thamin-i/grelot/wiki/Testing-and-packaging) for commands.

Pin actions to full upstream commit hashes and verify the corresponding release tags during review. Review the distribution image digests in [scripts/images](scripts/images) manually during monthly maintenance and when relevant advisories arrive.
