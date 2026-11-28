# Code signing policy

This page describes how releases of this fork of MuseLink are code signed,
as required by the SignPath Foundation terms for open source projects.

- Free code signing provided by [SignPath.io](https://about.signpath.io),
  certificate by [SignPath Foundation](https://signpath.org)

Status: an application to the SignPath Foundation open source program has
been prepared. Until it is approved, release builds remain unsigned and
Windows may show an unknown publisher prompt. Once approved, the Windows
installer and the portable package published on the
[Releases](https://github.com/liru55/MuseLink/releases) page will be signed
through the GitHub Actions release workflow in this repository, and every
signing request will be manually approved by an approver listed below
before the signature is applied.

## Team roles

- Committers and reviewers: [liru55](https://github.com/liru55)
  (repository owner; sole maintainer of this fork)
- Approvers: [liru55](https://github.com/liru55)

All team members use multi-factor authentication for both SignPath and
GitHub access.

## Privacy policy

This program will not transfer any information to other networked systems
unless specifically requested by the user or the person installing or
operating it.

MuseLink only connects to systems the user configures themselves: their
own Muse instance, reached over their own Tailscale network (Tailscale
Serve, tailnet only, by default). It collects no telemetry and sends no
usage data to the maintainers of this fork or to upstream. Tailscale's own
privacy policy applies to the Tailscale service itself.

---

この fork の Windows リリースは、承認され次第、SignPath Foundation の
オープンソース向け無料コード署名（提供：SignPath.io、証明書：SignPath
Foundation）で署名する予定です。承認までは無署名のまま配布します。
署名リクエストは毎回、上記の Approver が手動で承認します。
