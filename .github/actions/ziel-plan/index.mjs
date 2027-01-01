import { execFileSync } from 'node:child_process';
import { appendFileSync, readFileSync } from 'node:fs';

const stacks = {
  node: /\.(?:[cm]?[jt]sx?|vue|svelte)$/,
  php: /\.php$/,
  rust: /\.rs$/,
  go: /\.go$/,
  gradle: /\.(?:java|kt|groovy|scala)$/,
  tofu: /\.(?:tf|tofu|tfvars)$/
};
const profiles = new Set([
  'always',
  'code',
  'docs',
  'workflows',
  ...Object.keys(stacks)
]);
// GitHub names the workflow that started the run. That file holds the rules,
// unless a reusable workflow plans the jobs.
const [, caller = '', revision = ''] =
  /^[^/]+\/[^/]+\/(\.github\/workflows\/[^/]+)@(.*)/.exec(
    process.env.GITHUB_WORKFLOW_REF
  ) ?? [];

function classify(path, workflows) {
  // Only a workflow library can treat unrelated, standalone bodies as independent.
  // Caller workflows, actions and shared configuration still trigger all checks.
  if (
    workflows &&
    /^(?:\.github\/workflows\/_[\w-]+\.ya?ml|scripts\/[^/]+\.test\.ts)$/.test(
      path
    )
  )
    return 'workflows';
  if (/^(?:README|docs\/.+)\.md$/.test(path)) return 'docs';
  // Build scripts and shared configuration can affect every stack. Only
  // classify known source files. Unknown paths always restore the full plan.
  if (
    !/^(?:src|lib|tests?|internal|cmd|crates|packages|apps)\//.test(path) ||
    /(?:^|\/)(?:build\.rs|[^/]*\.config\.[^/]+|\.[^/]+)(?:\/|$)/.test(path)
  )
    return;
  return Object.keys(stacks).find((key) => stacks[key].test(path));
}

function covers(entry, path) {
  return entry.endsWith('/') ? path.startsWith(entry) : entry === path;
}

function assertLiteral(paths, label) {
  if (
    !Array.isArray(paths) ||
    paths.some(
      (path) =>
        typeof path !== 'string' ||
        !path ||
        path.startsWith('/') ||
        /(?:^|\/)\.{1,2}(?:\/|$)|[?*\\\r\n]/.test(path)
    )
  ) {
    throw new Error(
      `${label} must be literal repository paths or directory prefixes`
    );
  }
}

function object(input) {
  const value = JSON.parse(input);
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new Error('Expected a JSON object');
  }
  return value;
}

function readRules() {
  const jobs = object(process.env.INPUT_JOBS);
  const extra = object(process.env.INPUT_INCLUDE ?? '{}');
  const exclude = object(process.env.INPUT_EXCLUDE || '{}');
  const events = object(process.env.INPUT_EVENTS ?? '{}');
  const supported = new Set([
    'pull_request',
    'push',
    'merge_group',
    'workflow_dispatch'
  ]);
  const ids = Object.keys(jobs);
  if (
    !ids.length ||
    [
      ...Object.keys(extra),
      ...Object.keys(exclude),
      ...Object.keys(events)
    ].some((key) => !Object.hasOwn(jobs, key))
  ) {
    throw new Error(
      'Declare every job in jobs before adding paths or event rules'
    );
  }
  return ids.map((id) => {
    const types = [jobs[id]].flat();
    const paths = Object.hasOwn(extra, id) ? extra[id] : [];
    const excluded = Object.hasOwn(exclude, id) ? exclude[id] : [];
    if (
      !/^[A-Za-z_][A-Za-z0-9_-]*$/.test(id) ||
      id === 'plan' ||
      Object.hasOwn(Object.prototype, id) ||
      !types.length ||
      types.some((type) => !profiles.has(type))
    ) {
      throw new Error('Invalid job ID or CI profile');
    }
    assertLiteral(paths, 'Extra inputs');
    assertLiteral(excluded, `Excluded inputs of ${id}`);
    if (excluded.length && types.includes('always')) {
      throw new Error(`${id} always runs and cannot exclude paths`);
    }
    // A change to the rules or to an action must reach every job.
    const required = ['.github/actions/', caller, ...paths];
    const conflict = excluded.find((entry) =>
      required.some((path) => covers(entry, path) || covers(path, entry))
    );
    if (conflict) {
      throw new Error(
        `${id} cannot exclude ${JSON.stringify(conflict)}, which overlaps an included path, an action or the running workflow`
      );
    }
    const restricted = Object.hasOwn(events, id);
    if (
      restricted &&
      (!Array.isArray(events[id]) ||
        !events[id].length ||
        events[id].some((event) => !supported.has(event)))
    ) {
      throw new Error('Expected a non-empty array of CI events');
    }
    const eligible =
      !restricted || events[id].includes(process.env.GITHUB_EVENT_NAME);
    return { id, types, paths, excluded, eligible };
  });
}

const git = (...args) =>
  execFileSync('git', args, { stdio: ['ignore', 'pipe', 'pipe'] });

function readBases(hasExclusions) {
  const input = process.env['INPUT_EXCLUDE-BASES'];
  if (!input) return [];
  const bases = JSON.parse(input);
  // Git accepts pattern characters and names that GitHub reserves for refs
  // and object IDs. Allow simple literal names, then check Git's branch rules.
  if (
    !Array.isArray(bases) ||
    !bases.length ||
    bases.some(
      (base) =>
        typeof base !== 'string' ||
        !/^[\p{L}\p{M}\p{N}._/-]+$/u.test(base) ||
        base.startsWith('refs/') ||
        /^[a-f0-9]{40}$/i.test(base)
    )
  ) {
    throw new Error(
      'exclude-bases must be a non-empty JSON array of literal branch names'
    );
  }
  if (!hasExclusions) {
    throw new Error('exclude-bases requires at least one path in exclude');
  }
  for (const base of bases) git('check-ref-format', '--branch', base);
  return bases;
}

function pullRequestChanges(bases) {
  if (process.env.GITHUB_EVENT_NAME !== 'pull_request') return;
  const { pull_request: pr } = JSON.parse(
    readFileSync(process.env.GITHUB_EVENT_PATH, 'utf8')
  );
  const sha = process.env.GITHUB_SHA;
  const base = pr.base.sha;
  const head = pr.head.sha;
  if (
    ![base, head, sha].every(
      (ref) => typeof ref === 'string' && /^[a-f0-9]{40}$/.test(ref)
    )
  )
    return;
  // A stale event, a head-only checkout and a shallow checkout without the
  // merge parents all need a full run. Avoid API pagination and rename limits.
  if (
    git('show', '-s', '--format=%H %P', 'HEAD').toString().trim() !==
    [sha, base, head].join(' ')
  )
    return;
  const eligible =
    bases.includes(pr.base.ref) &&
    pr.base.ref === process.env.GITHUB_BASE_REF &&
    revision !== '' &&
    /\.ya?ml$/.test(caller);
  const diff = git(
    'diff',
    '--raw',
    '-z',
    '--no-renames',
    '--no-ext-diff',
    '--ignore-submodules=none',
    // A configured relative diff can hide changes above the working directory.
    ...(eligible ? ['--no-relative'] : []),
    base,
    sha,
    '--'
  );
  const entries = new TextDecoder('utf-8', { fatal: true })
    .decode(diff)
    .split('\0');
  if (entries.pop() !== '' || entries.length % 2 !== 0) return;
  const files = [];
  for (let i = 0; i < entries.length; i += 2) {
    // A symlink, executable, submodule or type change can affect other jobs.
    if (
      !/^:(?:000000|100644) (?:000000|100644) \w+ \w+ [AMD]$/.test(
        entries[i]
      ) ||
      /[\r\n\\]/.test(entries[i + 1])
    )
      return;
    files.push(entries[i + 1]);
  }
  return { files, applied: eligible && files.length > 0, pr };
}

// GitHub keeps one result per head commit, not per pull request. Another pull
// request with this head could target a branch that needs every job.
function isOnlyPullRequest({ number, head }) {
  try {
    const refs = execFileSync(
      'git',
      ['ls-remote', 'origin', 'refs/pull/*/head'],
      {
        stdio: ['ignore', 'pipe', 'pipe'],
        timeout: 10_000,
        env: { ...process.env, GIT_TERMINAL_PROMPT: '0' }
      }
    )
      .toString()
      .split('\n')
      .filter((line) => line.startsWith(`${head.sha}\t`));
    if (
      refs.length === 1 &&
      refs[0] === `${head.sha}\trefs/pull/${number}/head`
    )
      return true;
    console.log(
      `::notice::Another pull request has this head. Running all jobs. ${JSON.stringify(refs)}`
    );
  } catch {
    console.log('::notice::Cannot list the pull requests. Running all jobs.');
  }
  return false;
}

function readChanges(bases) {
  try {
    return pullRequestChanges(bases);
  } catch {
    console.log(
      '::notice::Cannot establish the complete change set. Running all jobs.'
    );
  }
}

// Planned jobs that the exclusions rule out. Each list has to cover the whole
// change or none of it. A list that covers only a part marks a mixed change or
// a move between areas, and those keep every job.
function unaffected(rules, files, plan) {
  // Without its name, a list could hide a change to the running workflow.
  if (!caller) return [];
  const ids = [];
  for (const { id, excluded } of rules) {
    const hits = files.filter((path) =>
      excluded.some((entry) => covers(entry, path))
    ).length;
    if (hits > 0 && hits < files.length) return [];
    if (hits > 0 && plan[id]) ids.push(id);
  }
  // Like the plan, the proposal needs at least one job.
  return ids.length < Object.values(plan).filter(Boolean).length ? ids : [];
}

const rules = readRules();
const hasExclusions = rules.some(({ excluded }) => excluded.length);
const bases = readBases(hasExclusions);
const active = rules.filter(({ eligible }) => eligible);
if (!active.length) throw new Error('No CI job is eligible for this event');
const mode = process.env.INPUT_MODE ?? 'shadow';
if (!['select', 'shadow'].includes(mode))
  throw new Error('Expected select or shadow');
const {
  files = [],
  applied: eligible = false,
  pr
} = readChanges(mode === 'select' ? bases : []) ?? {};

const full = Object.fromEntries(
  rules.map(({ id, eligible }) => [id, eligible])
);
const workflows = active.some(({ types }) => types.includes('workflows'));
const selected = new Set(
  active.filter(({ types }) => types.includes('always')).map(({ id }) => id)
);
let complete = files.length > 0;
for (const path of files) {
  const profile = classify(path, workflows);
  if (!profile) {
    complete = false;
    break;
  }
  let covered = false;
  for (const { id, types, paths } of active) {
    if (
      types.includes(profile) ||
      (profile !== 'docs' && types.includes('code')) ||
      paths.some((entry) => covers(entry, path))
    ) {
      selected.add(id);
      covered = true;
    }
  }
  if (!covered && profile !== 'docs') complete = false;
}
const proposed =
  complete && selected.size > 0
    ? Object.fromEntries(rules.map(({ id }) => [id, selected.has(id)]))
    : full;
console.log(`CI plan (${mode}): ${JSON.stringify(proposed)}`);

const candidate = { ...proposed };
let applied = eligible;
if (hasExclusions) {
  const ids = unaffected(rules, files, proposed);
  for (const id of ids) candidate[id] = false;
  // Ask the remote only when a job would be left out.
  applied = eligible && (!ids.length || isOnlyPullRequest(pr));
  console.log(
    `CI plan exclude (${applied ? 'applied' : 'shadow'}): ${JSON.stringify(ids)}`
  );
}
const jobs = mode === 'shadow' ? full : applied ? candidate : proposed;
appendFileSync(
  process.env.GITHUB_OUTPUT,
  `jobs=${JSON.stringify(jobs)}\nproposed=${JSON.stringify(candidate)}\n`
);
