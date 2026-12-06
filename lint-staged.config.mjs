export default {
  '*.rs': 'rustfmt --edition 2024 --config skip_children=true',
  '*.md': (files) =>
    files
      .filter((f) => !/(?:^|\/)(README|AGENTS)\.md$/.test(f))
      .map((f) => ['pnpm exec oxfmt', JSON.stringify(f)].join(' ')),
  '*.{json,jsonc,yml,yaml,mjs}': (files) =>
    files
      .filter((f) => !f.endsWith('/pnpm-lock.yaml'))
      .map((f) => 'pnpm exec oxfmt ' + JSON.stringify(f))
};
