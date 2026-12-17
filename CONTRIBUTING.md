# Contribute to Grelot

A reproducible example, a clearer installation step or a focused patch can all help. Read the [code of conduct](CODE_OF_CONDUCT.md) before participating.

## Start with a problem

[Search existing issues](https://github.com/thamin-i/grelot/issues) or [choose an issue form](https://github.com/thamin-i/grelot/issues/new/choose).
You can [suggest a wiki correction](https://github.com/thamin-i/grelot/issues/new?template=03-documentation.yml) without building Grelot. Include the page URL and the first step that was unclear.

Use invented notification text in reports, tests and screenshots. Remove private paths, usernames and lock tokens. Keep Pending databases private. For suspected vulnerabilities, [contact the maintainer privately](.github/SUPPORT.md#security).

## Send a change

1. Follow the [contribution guide](https://github.com/thamin-i/grelot/wiki/Contributing) to fork Grelot and create a branch from `main`. Choose a [native build](https://github.com/thamin-i/grelot/wiki/Build-from-source) or the [Docker test environment](https://github.com/thamin-i/grelot/wiki/Testing-and-packaging).
2. Keep the patch focused. For a bug, reproduce it first and add a regression test when practical. Update affected examples, help or guides.
3. Check what changed. For documentation, verify the links and commands you edited. For code, run the [relevant checks](https://github.com/thamin-i/grelot/wiki/Testing-and-packaging#fast-local-checks). For desktop behavior, describe the session and what you observed.
4. Review `git diff --cached` and run `git diff --cached --check` before committing. Keep generated files, logs and local state out of the patch.
5. [Open a pull request](https://github.com/thamin-i/grelot/compare) against `main`. Explain the result, tests run and any gaps. Mention affected distributions, compatibility changes and the reason for any new dependency.

You can submit a patch even if you only have one distribution available. Leave unrelated checks out of the pull request. Grelot uses the [Beerware license](LICENSE).
