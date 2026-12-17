# Grelot security policy

## Report a vulnerability

[Send a private report on GitHub](https://github.com/thamin-i/grelot/security/advisories/new) or email [Thamin](mailto:github@thamin.ovh). Please keep details and proposed fixes out of public issues, discussions and pull requests while we investigate.

Include what you know, even if you cannot reproduce the problem consistently.

- The affected Grelot version or commit, installation method, distribution and architecture.
- What could happen, who could be affected and what conditions trigger the problem.
- The smallest example you can provide using invented notifications. A short, redacted diagnostic excerpt can help.

Keep real messages, Pending databases, credentials, lock tokens and identifying paths private. Review screenshots for unrelated windows and notifications before sharing.

## Supported versions

| Build | Security support |
| --- | --- |
| Latest stable release | Supported once available |
| Latest release candidate | Supported |
| Earlier stable releases and superseded candidates | Unsupported |
| Development branch (`main`) | Experimental. Reports are welcome. |

Check [Grelot releases](https://github.com/thamin-i/grelot/releases) for the latest builds. If you found a problem on an older version, please report it privately if it might still affect a supported build.

## Response and disclosure

Thamin aims to acknowledge reports within **seven calendar days** on a best-effort basis. This target covers acknowledgment. Resolution time depends on the impact, investigation and testing needed.

We assess relevant security reports and dependency advisories as they arrive, independently of monthly maintenance. We keep the investigation private and coordinate the timing and scope of disclosure with the reporter.

We publish fixes through [Grelot releases](https://github.com/thamin-i/grelot/releases) and describe affected versions, mitigations and upgrade steps in release notes or [security advisories](https://github.com/thamin-i/grelot/security/advisories). Follow the [upgrade guide](https://github.com/thamin-i/grelot/wiki/Updates-and-removal#upgrade) to install a matching daemon and CLI and restart Grelot.
