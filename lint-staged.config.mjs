export default {
  '*.rs': 'rustfmt --edition 2024 --config skip_children=true',
  '*.md': (files) =>
    files
      .filter((f) => !/(?:^|\/)(README|AGENTS)\.md$/.test(f))
      .map((f) => ['pnpm exec oxfmt', JSON.stringify(f)].join(' ')),
  '*.{json,jsonc,yml,yaml,mjs}': (files) => {
    const paths = files.filter((f) => !f.endsWith('/pnpm-lock.yaml'));
    const tasks = paths.map((f) => 'pnpm exec oxfmt ' + JSON.stringify(f));
    if (paths.includes(process.cwd() + '/package.json')) {
      tasks.unshift('node scripts/order-root-package.mjs --write');
    }
    return tasks;
  }
};
