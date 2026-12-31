// Which release lines a build publishes. Nothing is imported here, so that
// tests/site-parts.test.mjs can load the file without the site's dependencies.

type Ref =
  | string
  | { tag: string; label?: string }
  | { branch: string; label?: string };

const tagOf = (ref: Ref) =>
  typeof ref === 'object' && 'tag' in ref ? ref.tag : undefined;

/**
 * Reads DOCS_SOURCE: nothing for the checkout, every line for `releases`, and
 * the second of four parts for `releases 2/4`. Anything else is an error. A typo
 * would build other pages than intended and still pass.
 */
export function readSource(value = '') {
  if (value === '' || value === 'checkout') return undefined;
  const match = /^releases(?: ([1-9]\d*)\/([1-9]\d*))?$/.exec(value);
  const part = Number(match?.[1] ?? 1);
  const parts = Number(match?.[2] ?? 1);
  if (!match || part > parts) {
    throw new Error(
      `DOCS_SOURCE is "${value}". Use "checkout", "releases" or ` +
        '"releases N/M" with 1 <= N <= M.'
    );
  }
  return { part, parts };
}

/**
 * Whether a part draws this social card of the newest release. Every part builds
 * the pages of that release, so the parts share its cards by the last byte of
 * their address, and together they draw each one once. Only an address that ends
 * in a hash of nuxt-og-image has such a byte. Every part draws any other card.
 */
export function drawsCard(
  card: string,
  { part, parts }: { part: number; parts: number }
) {
  const hash = /^\/_og\/s\/o_[0-9a-f]{14}([0-9a-f]{2})\.png$/.exec(card);
  return !hash || !((parseInt(hash[1]!, 16) - part) % parts);
}

/**
 * One part of the lines, given newest first, with the tags that redirect to
 * them. A part takes every `parts`-th minor version. It also keeps the newest
 * release, because the pages of the other lines link to it, and a branch takes
 * the place this leaves free. Without a minor version, the position counts, so
 * that no line can fall out of every part.
 */
export function takePart<T extends Ref>(
  lines: T[],
  releaseAliases: Record<string, string[]>,
  { part, parts }: { part: number; parts: number }
) {
  // A part does not see the others, so every build compares the addresses of all
  // lines. One without a label is at its own tag and gets no redirects.
  const segments = lines.flatMap((ref: Ref) => {
    if (typeof ref === 'string') return [ref];
    const name = 'tag' in ref ? ref.tag : ref.branch;
    return ref.label ? [ref.label, ...(releaseAliases[name] ?? [])] : [name];
  });
  const twice = segments.find((name, index) => segments.indexOf(name) < index);
  if (twice !== undefined) {
    throw new Error(`Two versions of the site would answer at "/${twice}".`);
  }

  const [newest] = lines;
  const refs = lines.filter((ref, index) => {
    const tag = tagOf(ref) ?? tagOf(newest!) ?? '';
    const minor = Number(/\d\.(\d+)/.exec(tag)?.[1] ?? index);
    return ref === newest || !((minor - part) % parts);
  });
  const tags = refs.map(tagOf).filter((tag) => tag !== undefined);
  return {
    refs,
    releaseAliases: Object.fromEntries(
      tags.map((tag) => [tag, releaseAliases[tag] ?? []])
    )
  };
}
