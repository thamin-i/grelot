# Preparing a Grelot release

For installation, use the [package guide](installation.md). The [Release workflow](https://github.com/thamin-i/grelot/actions/workflows/release.yml) prepares a draft. Only a maintainer publishes it.

## Rehearse on main

Wait for the latest push to `main` to pass Grelot CI, then choose **Run workflow** on `main`. This builds the same seven files as a tagged release. The rehearsal records genuine GitHub build attestations for the main-branch commit. It never creates a tag, draft or published release. Treat the seven-day workflow artifacts as test builds. A release must have provenance for its exact tag.

Pull requests touching release tooling exercise packaging and the installed tests with read-only permissions. They cannot invoke the signing or draft jobs. Run `python3 tests/release.py` for the offline contract checks.

For 1.0.0, run two independent rehearsals on the same reviewed main commit.
Download each run’s `qualified` artifact into a different directory and
retain the workflow logs and attestation results. From that commit, verify
each set against the release workflow and compare the seven original files.

```sh
export GITHUB_REF=refs/heads/main
GITHUB_SHA=$(git rev-parse HEAD)
export GITHUB_SHA
scripts/verify-attestations first/assets &&
  scripts/verify-attestations second/assets &&
  python3 scripts/release.py compare first second
```

Check the run IDs and commit in both workflow records. Matching bytes alone
cannot establish independent builds. Investigate any difference before
requesting tag approval. After a change, repeat both runs on the new commit.

## Prepare a version

1. Update the workspace version, Cargo.lock, the first Debian changelog entry, installation examples and release notes in a pull request. Keep the preceding published version as the second changelog entry for upgrade and rollback. A missing earlier package blocks qualification.
2. Use `X.Y.Z-rc.N` with Debian version `X.Y.Z~rc.N-1` for a pre-release, or `X.Y.Z` with `X.Y.Z-1` for stable. Keep the Debian revision separate. Run `python3 scripts/release.py version` to check the pair.
3. After merge, wait for the exact main commit to pass CI and complete a rehearsal. Review the license and dependency changes, verify the release owner and inspect the two package reports.
4. The owner creates the matching `v` tag on that validated commit. Check the target before pushing. The tag is permanent, even if a later build fails. A source change requires a new version and tag.

The workflow vendors the locked dependencies once, verifies the archive against Git and builds the two amd64 package pairs offline. Disposable i3 sessions exercise the independent CLI, fresh installation, upgrade with the old daemon running, rollback, migration, removal and restoration of the previous provider. Release candidates retain pre-release status.

## Review and publish

Check the green tag workflow, the release notes, pre-release flag, target commit and exactly seven draft attachments. A failed upload may leave an incomplete draft. Never publish it. GitHub Actions cannot replace an existing draft or release through this workflow.

From a clean checkout of the exact tag with the GitHub CLI signed in as the owner, run `scripts/verify-draft`. It checks the repository immutability setting, downloads the draft, validates both manifests and verifies the workflow, tag and commit behind each attestation. Keep admin credentials out of CI.

Complete the human desktop, recovery, accessibility and resilience review for these exact hashes, including the required installed rehearsals on both distributions. Record the qualification decision separately. A rebuild invalidates evidence for any changed bytes. Resolve blockers before approval.

Only after approval, open the draft on [GitHub Releases](https://github.com/thamin-i/grelot/releases) and choose **Publish release**. Published assets are immutable. Publish a new version for corrections. Verify the public release with `gh release verify TAG --repo thamin-i/grelot`.

## Verify a download

Use `SHA256SUMS.downloads` for the public filenames. The separate `SHA256SUMS` records the same five payloads under their original build paths. For releases made by this workflow, replace `TAG` and `FILE` below with the actual release tag and downloaded filename.

```sh
gh attestation verify FILE --repo thamin-i/grelot \
  --signer-workflow thamin-i/grelot/.github/workflows/release.yml \
  --source-ref refs/tags/TAG --deny-self-hosted-runners
```

This checks provenance for a release build. It does not configure an APT repository or sign Debian package metadata.
