---
title: 'Decisions'
description: 'The decision log: every architecture decision recorded for forgemap.'
icon: lucide:gavel
fullWidth: true
---

A decision earns an ADR when it constrains work that comes later and its reasoning would
otherwise be lost: a choice between real alternatives, a convention every part of the
project has to follow, a trade-off that looks like a mistake until the reason is known.
Feature behavior, rules and parameters are not decisions this log records; they live on
pages that can be edited. Records are short and append-only — a reversed decision is
written as a new ADR that supersedes the old one, never as an edit or an amendment to
it.

| ADR                               | Decision                                                           | Status   | Date       |
| :-------------------------------- | :----------------------------------------------------------------- | :------- | :--------- |
| [ADR-1](/adr/native-runtime)      | Ship a native Rust executable                                      | accepted | 2026-12-05 |
| [ADR-2](/adr/declarative-config)  | Read YAML and JSON configuration                                   | accepted | 2026-12-05 |
| [ADR-3](/adr/update-check)        | Update checks follow the install path                              | accepted | 2026-12-04 |
| [ADR-4](/adr/distribution-trust)  | Bind native packages and updates to a signed release               | accepted | 2026-12-05 |
| [ADR-5](/adr/agent-integration)   | Coding agents use the CLI                                          | accepted | 2026-12-05 |
| [ADR-6](/adr/homebrew-tap)        | Publish to Homebrew through a shared tap                           | accepted | 2026-12-07 |
| [ADR-8](/adr/mcp-server)          | Serve programs without a shell over MCP                            | accepted | 2026-12-08 |
| [ADR-9](/adr/mirrors)             | Keep bare mirrors under the Git marker                             | accepted | 2026-12-14 |
| [ADR-10](/adr/backup-archives)    | Leave backup archives to dedicated tools                           | accepted | 2026-12-14 |
| [ADR-11](/adr/local-t3-code)      | Register local projects through the T3 Code CLI                    | accepted | 2026-12-29 |
| [ADR-12](/adr/t3-project-removal) | Limit T3 project removal to the checkout deletion that prompted it | accepted | 2026-12-29 |

ADR-1 through ADR-8 predate the log's current format. Their dates come from the commits
that added the records. ADR-8
partly supersedes ADR-5: the CLI and the skill stay the way for agents with a shell.
There is no ADR-7; it was removed together with the local web interface it described.
