export default defineAppConfig({
  duxt: {
    sources: [
      {
        path: 'docs',
        version: 'main',
        status: 'upcoming',
        generated: [
          {
            type: 'changelog',
            path: 'CHANGELOG.md',
            label: 'Releases',
            navigation: 'navigation'
          }
        ],
        origin: { repo: 'kirchDev/forgemap', ref: 'dev', path: 'docs' }
      },
      // The released docs beside it, so that the version switcher is there too.
      {
        repo: 'kirchDev/forgemap',
        path: 'docs',
        refs: [{ tag: 'latest' }]
      }
    ],
    sourceOptions: { defaultRef: 'main', showRepo: false }
  }
});
