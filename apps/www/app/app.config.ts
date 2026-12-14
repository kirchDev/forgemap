import schema from '../../../forgemap.schema.json';

// The schema accepts Codeberg as a reserved type. It uses the Git adapter.
const forgeAdapterCount = schema.$defs.forge.properties.type.enum.filter(
  (type) => type !== 'codeberg'
).length;

export default defineAppConfig({
  duxt: {
    title: 'forgemap',
    // Generated from docs/_assets/brand/brand.json.
    logo: {
      src: '/wordmark.svg',
      srcDark: '/wordmark-dark.svg',
      alt: 'forgemap'
    },
    ogImage: { accent: '#fb923c', theme: 'dark' },
    locales: ['en-GB'],
    // The answer would go nowhere: the site is static and collects nothing.
    feedback: false,
    navigation: [
      { label: 'Docs', icon: 'lucide:book-open-text' },
      // Built from CHANGELOG.md, see `generated` in `sources/`.
      { label: 'Releases', to: '/releases', icon: 'lucide:tag' }
    ],
    feed: { path: '/releases', title: 'forgemap releases' },
    sidebar: { pageIcons: false },
    // Nobody needs the decisions to use the tool, so they stand with the other
    // pages about the project.
    decisionLog: { section: 'contributing' },
    sections: [
      {
        label: 'Getting started',
        to: '/getting-started',
        icon: 'lucide:rocket'
      },
      {
        label: 'Configuration',
        to: '/configuration',
        icon: 'lucide:settings'
      },
      {
        label: 'Repositories',
        to: '/repositories',
        icon: 'lucide:folder-git-2'
      },
      { label: 'Collection', to: '/collection', icon: 'lucide:layers' },
      { label: 'Integrations', to: '/integrations', icon: 'lucide:plug' },
      { label: 'Contributing', to: '/contributing', icon: 'lucide:hammer' }
    ],
    links: [
      {
        icon: 'simple-icons:github',
        to: 'https://github.com/kirchDev/forgemap',
        label: 'GitHub'
      }
    ],
    legal: {
      imprint: 'https://kirch.dev/impressum',
      privacyPolicy: 'https://kirch.dev/datenschutz'
    },
    footer: {
      copyright: `© ${new Date().getFullYear()} IT-Dienstleistungen Titus Kirch`
    },
    landing: {
      badge: {
        label: '{version} released',
        icon: 'lucide:rocket',
        variant: 'default',
        to: '/releases'
      },
      headline: 'Every repository in its place',
      description:
        'forgemap clones each repository to <root>/<forge>/<namespace>/<repo>, across GitHub, GitLab, Gitea, Azure DevOps and plain Git, and finds it again from anywhere.',
      command: {
        sync: 'install',
        choices: [
          {
            label: 'Homebrew',
            os: ['macos', 'linux'],
            command: 'brew install kirchdev/tap/forgemap'
          },
          {
            label: 'npm',
            os: ['windows'],
            command: 'npm install -g forgemap'
          },
          {
            label: 'cargo binstall',
            command:
              'cargo binstall --only-signed --strategies crate-meta-data forgemap'
          },
          {
            label: 'cargo install',
            command: 'cargo install --locked forgemap'
          }
        ]
      },
      actions: [
        {
          label: 'Get started',
          to: '/getting-started',
          icon: 'lucide:arrow-right'
        },
        {
          label: 'Compare tools',
          to: '/getting-started/comparison',
          icon: 'lucide:scale',
          variant: 'outline'
        }
      ],
      stats: [
        {
          value: String(forgeAdapterCount),
          label: 'forge adapters',
          icon: 'lucide:git-branch'
        }
      ],
      demo: {
        height: 'auto',
        tabs: [
          {
            label: 'Terminal',
            terminal: [
              { prompt: '~/projects $' },
              { command: 'forgemap list --format slug' },
              { output: 'acme/api\nacme/docs\nplatform/web' },
              { command: 'forgemap cd api' },
              { prompt: '~/projects/github/acme/api $' },
              { command: 'git status -sb' },
              { output: '## main...origin/main' },
              { command: 'forgemap open --print' },
              { output: 'https://github.com/acme/api' }
            ]
          }
        ]
      },
      showcase: [
        {
          badge: 'Configuration',
          icon: 'lucide:settings',
          title: 'Choose where your repositories go',
          description:
            'Keep checkouts from different forges under one root. Map each forge to a local directory in your config.',
          bullets: [
            {
              label: 'Resolve the root relative to the config file.',
              icon: 'lucide:folder-tree'
            },
            {
              label: 'Use GitHub by default for slugs such as acme/api.',
              icon: 'lucide:git-branch'
            },
            {
              label: 'Put work:platform/web under gitlab/platform/web.',
              icon: 'lucide:folder-git-2'
            }
          ],
          action: { label: 'Configure forges', to: '/configuration/forges' },
          demo: {
            type: 'code',
            files: [
              {
                name: 'forgemap.config.yaml',
                language: 'yaml',
                code: `root: .
defaultForge: github
forges:
  github:
    type: github
    host: github.com
    dir: github
  work:
    type: gitlab
    host: gitlab.example.com
    dir: gitlab`
              }
            ]
          }
        },
        {
          badge: 'Collection',
          icon: 'lucide:layers',
          title: 'Work across your collection',
          description:
            'Inspect, sync, and search repositories across your configured forges from a single directory.',
          bullets: [
            {
              label: 'See the branch and local changes in each checkout.',
              icon: 'lucide:git-branch'
            },
            {
              label: 'Preview fetches before contacting remotes.',
              icon: 'lucide:download'
            },
            {
              label: 'Find matches in tracked files.',
              icon: 'lucide:search'
            }
          ],
          action: {
            label: 'Check status and sync',
            to: '/collection/status-and-sync'
          },
          demo: {
            type: 'terminal',
            title: 'Terminal',
            terminal: [
              { prompt: '~/projects $' },
              { command: 'forgemap status' },
              {
                output: `  ├─github
  │  └─acme
  │    └─api  ✓  main  0f73ba0 2 hours ago
  └─work
    └─platform
      └─web  ●  main  c11d2b8 3 hours ago`
              },
              { command: 'forgemap sync --dry-run' },
              { output: 'Would fetch acme/api\nWould fetch platform/web' },
              { command: 'forgemap grep TODO' },
              {
                output: `==> github:acme/api <==
README.md:3:TODO: Add a health check.
==> work:platform/web <==
README.md:3:TODO: Add a status page.`
              }
            ]
          }
        }
      ],
      featuresTitle: 'Manage your repositories',
      features: [
        {
          title: 'Predictable layout',
          description:
            'Every clone goes to <root>/<forge.dir>/<namespace…>/<repo>. GitLab and Git forges support nested namespaces.',
          icon: 'lucide:folder-tree'
        },
        {
          title: 'Any slug you have',
          description:
            'owner/repo, forge:group/sub/repo, an HTTPS URL or an SSH address all resolve to the same checkout.',
          icon: 'lucide:link'
        },
        {
          title: 'List and fuzzy search',
          description:
            'list shows every local repository; cd, path and open take the same fuzzy terms.',
          icon: 'lucide:search'
        },
        {
          title: 'Forge-aware',
          description:
            'GitHub through gh, GitLab through glab, Gitea through gt; Git and Azure DevOps with plain git clone.',
          icon: 'lucide:git-branch'
        },
        {
          title: 'Linked worktrees',
          description:
            'Check out another branch in a linked worktree and find it from the same collection.',
          icon: 'lucide:git-fork'
        },
        {
          title: 'Safe cleanup',
          description:
            'cleanup and delete remove a clone only when it is clean, fully pushed, free of stashes and still on its remote.',
          icon: 'lucide:shield-check'
        },
        {
          title: 'Import existing trees',
          description:
            'import adopts a folder already laid out by server, owner and repository, and derives a config from it.',
          icon: 'lucide:folder-input'
        },
        {
          title: 'Tags and freeze',
          description:
            'Tag repositories to filter collection commands. Freeze a checkout to skip it when pulling updates or cleaning up.',
          icon: 'lucide:tags'
        }
      ],
      highlightsTitle: 'More tools for your collection',
      highlights: [
        {
          title: 'Find and fetch repositories through MCP',
          icon: 'lucide:cable'
        },
        {
          title: 'Complete commands and repository slugs in your shell',
          icon: 'lucide:terminal'
        },
        {
          title: 'Verify and install signed standalone updates',
          icon: 'lucide:file-lock'
        },
        {
          title: 'Set Git identities by forge or namespace',
          icon: 'lucide:user-cog'
        },
        {
          title: 'Back up and restore your clone list',
          icon: 'lucide:archive-restore'
        },
        {
          title: 'See disk usage by forge and namespace',
          icon: 'lucide:hard-drive'
        }
      ]
    }
  }
});
