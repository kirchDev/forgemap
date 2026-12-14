---
title: 'Leave backup archives to dedicated tools'
description: 'Use forgemap mirrors as input to backup tools and keep backup storage and credentials outside the CLI.'
status: 'accepted'
date: '2026-12-14'
---

# ADR-0009 — Leave backup archives to dedicated tools

## Context

A server can use forgemap to maintain local mirrors of its repositories. Recovering those repositories after losing the server also requires copies stored elsewhere, with their own access and retention policies. The local mirror layout gives a backup tool a source to read.

## Decision

forgemap owns the local repository layout, including provisioning mirrors and reporting which local repositories changed during synchronization. Dedicated backup tools own archive creation, encryption, upload, retention, verification, and restoration from archives. The `forgemap backup` and `restore` commands continue to record the repository list and clone missing repositories from it, respectively.

## Consequences

Server operators configure a separate backup tool and keep its encryption keys, upload credentials, and storage policies there. Developer installs avoid cloud-storage and archive-encryption dependencies.

Repository operations can still contact their forges. The network policy in [ADR-3](/adr/update-check) governs update metadata, which only explicit `self-update` and the detached refresh worker fetch. Calls to backup storage belong to the backup tool.

## Alternatives considered

- **Full backup tooling in forgemap.** Tools such as restic and Borg already handle archive encryption, retention, and verification. Bringing those responsibilities into forgemap would add storage integrations, key handling, and security maintenance to the CLI.
- **Only `git bundle` in forgemap.** A backup script can call `git bundle` directly and use its own archive names and storage layout. Adding bundle creation to forgemap would make those choices part of the CLI's contract.
