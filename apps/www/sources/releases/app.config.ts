export default defineAppConfig({
  duxt: {
    sources: [
      {
        repo: 'kirchDev/forgemap',
        path: 'docs',
        generated: [
          {
            type: 'changelog',
            path: 'CHANGELOG.md',
            label: 'Releases',
            navigation: 'navigation'
          }
        ],
        // Only the latest release: older ones may lack the docs this site renders.
        refs: [
          { tag: 'latest', default: true },
          { branch: 'main', status: 'upcoming' }
        ]
      }
    ],
    sourceOptions: { showRepo: false }
  }
});
