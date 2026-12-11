export default defineAppConfig({
  duxt: {
    title: 'forgemap',
    // The /f/orgemap wordmark of the README, from docs/_assets/brand.
    logo: {
      src: '/wordmark.svg',
      srcDark: '/wordmark-dark.svg',
      alt: 'forgemap'
    },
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
        },
        {
          label: 'Configure forges',
          to: '/configuration',
          icon: 'lucide:settings',
          variant: 'outline'
        }
      ],
      demo: {
        height: '16rem',
        tabs: [
          {
            label: 'Terminal',
            terminal: [
              { prompt: '~ $' },
              { command: 'forgemap clone kirchDev/laravel-pbac' },
              {
                output:
                  '\u001B[32m✔\u001B[39m Cloned kirchDev/laravel-pbac → ~/projects/comGithub/kirchDev/laravel-pbac'
              },
              { command: 'forgemap cd pbac' },
              { prompt: '~/projects/comGithub/kirchDev/laravel-pbac $' }
            ]
          }
        ]
      },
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
          title: 'Sync and status',
          description:
            'sync fetches every clone in parallel; status shows branch, dirty state and divergence per repository.',
          icon: 'lucide:refresh-cw'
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
          title: 'Signed releases',
          description:
            'One native binary for Linux, macOS and Windows; self-update checks its signature before replacing anything.',
          icon: 'lucide:file-lock'
        }
      ]
    }
  }
});
