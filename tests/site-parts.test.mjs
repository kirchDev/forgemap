import assert from 'node:assert/strict';
import { test } from 'node:test';
import { drawsCard, readSource, takePart } from '../apps/www/sources/parts.ts';

// As duxt lists the versions: the newest first and the branch last.
const line = (tag, label) => ({ tag, label });
const main = { branch: 'main', status: 'upcoming' };
const before = Array.from({ length: 19 }, (_, index) =>
  line(`v0.${28 - index}.2`, `0.${28 - index}.x`)
);
const sites = {
  'lines before 1.0': [...before, main],
  'a newest 1.x line': [line('v1.3.2', '1.x'), ...before, main],
  'an older 1.x line': [
    line('v2.0.0', '2.x'),
    line('v1.3.2', '1.x'),
    ...before,
    main
  ],
  'one minor version twice': [line('v1.28.0', '1.28.x'), ...before, main],
  'a newest pre-release': [line('v0.29.0-beta.2', '0.29.x'), ...before, main],
  'missing minor versions': [
    ...before.filter((_, index) => index % 4 !== 1 && index !== 8),
    main
  ],
  'a single line': before.slice(0, 1),
  'fewer lines than parts': [...before.slice(0, 2), main],
  'no release': [main],
  'an unreadable version': [
    ...before.slice(0, 6),
    { tag: 'stable' },
    { tag: 'v7' },
    ...before.slice(6),
    main
  ],
  'an unreadable newest version': [{ tag: 'stable' }, ...before, main]
};
// Each line also answers for its older tags.
const aliasesOf = (lines) =>
  Object.fromEntries(
    lines
      .filter(({ tag }) => tag)
      .map(({ tag }) => [tag, [tag, `${tag}-older`]])
  );
const split = (lines, aliases, parts) =>
  Array.from({ length: parts }, (_, index) =>
    takePart(lines, aliases, readSource(`releases ${index + 1}/${parts}`))
  );

for (const [name, lines] of Object.entries(sites)) {
  const aliases = aliasesOf(lines);

  test(`the whole site has ${name}`, () => {
    assert.deepEqual(takePart(lines, aliases, readSource('releases')), {
      refs: lines,
      releaseAliases: aliases
    });
  });

  for (let parts = 1; parts <= 6; parts++) {
    test(`${parts} parts together have ${name}`, () => {
      const shares = split(lines, aliases, parts);
      const name = (line) => line.label ?? line.tag ?? line.branch;
      const built = (line) =>
        shares.filter(({ refs }) => refs.includes(line)).length;

      // duxt serves the first version at `/`.
      for (const { refs } of shares) assert.equal(refs[0], lines[0]);
      assert.deepEqual(
        lines.map((line) => [name(line), built(line)]),
        lines.map((line, index) => [name(line), index === 0 ? parts : 1])
      );

      for (const { refs, releaseAliases } of shares) {
        assert.deepEqual(releaseAliases, aliasesOf(refs));
      }
      assert.deepEqual(
        Object.assign({}, ...shares.map((share) => share.releaseAliases)),
        aliases
      );
    });
  }
}

// A pull request waits for the slowest part.
test('the parts are equally long', () => {
  const lines = sites['lines before 1.0'];
  for (let parts = 1; parts <= 6; parts++) {
    const lengths = split(lines, {}, parts).map(({ refs }) => refs.length);
    assert.ok(Math.max(...lengths) - Math.min(...lengths) <= 1, `${lengths}`);
  }
});

test('the parts draw each card of the newest release once', () => {
  for (let parts = 1; parts <= 6; parts++) {
    for (let byte = 0; byte < 256; byte++) {
      const id = `c0ffeec0ffeec0${byte.toString(16).padStart(2, '0')}`;
      const drawn = Array.from({ length: parts }, (_, index) =>
        drawsCard(`/_og/s/o_${id}.png`, { part: index + 1, parts })
      );
      assert.equal(drawn.filter(Boolean).length, 1, `${id} in ${parts} parts`);
    }
  }
});

test('every part draws a card whose address has another form', () => {
  const hash = '0123456789abcdef';
  for (const card of [
    '/_og/s/renamed.png',
    '/_og/s/foo-a1.png',
    '/_og/s/w_1200,title_Hello-a1.png',
    `/_og/s/o_${hash.slice(1)}.png`,
    `/_og/s/o_${hash}0.png`,
    `/_og/s/o_${hash.toUpperCase()}.png`,
    `/_og/s/o_${hash}.jpeg`,
    `/_og/s/o_${hash}.png?v=2`,
    `/_og/d/o_${hash}.png`,
    `/docs/_og/s/o_${hash}.png`,
    ''
  ]) {
    for (let part = 1; part <= 4; part++) {
      assert.ok(drawsCard(card, { part, parts: 4 }), `${card} in part ${part}`);
    }
  }
});

test('DOCS_SOURCE names the checkout, every line or one part', () => {
  for (const value of [undefined, '', 'checkout']) {
    assert.equal(readSource(value), undefined);
  }
  assert.deepEqual(readSource('releases'), { part: 1, parts: 1 });
  assert.deepEqual(readSource('releases 1/1'), { part: 1, parts: 1 });
  assert.deepEqual(readSource('releases 2/4'), { part: 2, parts: 4 });
  assert.deepEqual(readSource('releases 10/12'), { part: 10, parts: 12 });
});

for (const value of [
  'releases 5/4',
  'releases 0/4',
  'releases 1/0',
  'releases 0/0',
  'releases -1/4',
  'releases 1.5/4',
  'releases 1/2/3',
  'releases x/4',
  'releases 1/x',
  'releases 1',
  'releases /4',
  'releases 1/',
  'releases 01/4',
  'releases ',
  'releases  1/4',
  'releases 1/4 ',
  'releases 1/4\n',
  'releases1/4',
  'release 1/4',
  'release',
  'Releases',
  'checkout 1/4',
  'main'
]) {
  test(`DOCS_SOURCE refuses ${JSON.stringify(value)}`, () => {
    assert.throws(
      () => readSource(value),
      ({ message }) => message.includes(`"${value}"`)
    );
  });
}

// With four parts, 0.13.x and 0.14.x are never in the same one.
const collisions = {
  'two labels': ['0.14.x', (line) => (line.label = '0.14.x')],
  'a label and the branch': ['main', (line) => (line.label = 'main')],
  'a label and its own tag': ['v0.13.2', (line) => (line.label = 'v0.13.2')],
  'two tags': ['v0.14.2', (_, tags) => tags.push('v0.14.2')],
  'a tag and a label': ['0.14.x', (_, tags) => tags.push('0.14.x')],
  'a tag and the branch': ['main', (_, tags) => tags.push('main')]
};
for (const [name, [address, collide]] of Object.entries(collisions)) {
  test(`every build refuses one address for ${name}`, () => {
    const lines = structuredClone(sites['lines before 1.0']);
    const aliases = aliasesOf(lines);
    const line = lines.find(({ label }) => label === '0.13.x');
    collide(line, aliases[line.tag]);
    for (const source of ['', ' 1/4', ' 2/4', ' 3/4', ' 4/4']) {
      assert.throws(
        () => takePart(lines, aliases, readSource(`releases${source}`)),
        ({ message }) => message.includes(`"/${address}"`)
      );
    }
  });
}
