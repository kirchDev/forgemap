---
title: 'forgemap documentation'
description: 'Clone every repository into one predictable local layout, find it again from anywhere, and work across the whole collection.'
icon: lucide:book-open-text
---

forgemap gives every checkout a fixed place under one local root, whatever forge it
came from. Run `forgemap clone owner/repo` once, and the repository lands at
`<root>/<forge directory>/<namespace…>/<repository>`.

```bash
forgemap clone kirchDev/forgemap
forgemap cd forgemap
```

Start with the install and the first run, then configure your forges and work with
the collection.

## Sections

::page-cards
::

- **[Getting started](/getting-started/installation)**: install forgemap, write a
  config, and clone a first repository into the layout. The layout page explains the
  paths forgemap manages and the slugs that name them.
- **[Configuration](/configuration/config-file)**: one YAML or JSON file describes the
  root, the forges and their directories. These pages cover the file, each kind of
  forge, Git identity profiles, hooks, and the check that confirms the setup.
- **[Repositories](/repositories/clone)**: a slug identifies a repository consistently
  across these commands. They put checkouts into the layout, keep them there when a
  repository moves, and remove them only when the work in them is safe.
- **[Collection](/collection/find-and-open)**: these commands treat the configured
  collection as one thing. Find a checkout by a fragment of its name, check and fetch
  all of them, search them, run programs in them and see what uses the disk.
- **[Integrations](/integrations/shell-integration)**: forgemap works inside your shell
  through a wrapper and completion, inside coding agents through a skill, and inside
  programs without a shell through MCP. `self-update` keeps the installation current.
- **[Contributing](/contributing)**: how forgemap releases are signed, verified and
  published, and how this website is built.
