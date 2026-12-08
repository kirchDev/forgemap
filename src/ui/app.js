const $ = (id) => document.getElementById(id);

// Only this page knows the secret. It is not stored, so it ends with the page.
const meta = document.querySelector('meta[name=secret]');
const secret = meta.content;
meta.remove();

const titles = {
  repos: 'Repositories',
  cleanup: 'Clean up',
  stats: 'Disk space'
};
const sources = {
  repos: '/api/checkouts',
  cleanup: '/api/cleanup',
  stats: '/api/stats'
};

/** What the server sent last for each view. */
const data = {};
const loading = {};
const errors = {};
/** The rows that match the search, or null without a search. */
let found = null;
let selected = null;
let action = '';
/** The numbers of the candidates to delete, as the server sent them. */
const checked = new Set();
let deleting = false;
/** Whether the result of a deletion never arrived. */
let unknown = false;

/** Build an element. Text never becomes HTML. */
function el(tag, className, ...children) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  node.append(...children);
  return node;
}

async function request(path, body) {
  const options = { headers: { 'X-Forgemap-Secret': secret } };
  if (body) {
    options.method = 'POST';
    options.headers['Content-Type'] = 'application/json';
    options.body = JSON.stringify(body);
  }
  let response, value;
  try {
    response = await fetch(path, options);
    value = await response.json();
  } catch {
    throw new Error(
      deleting || unknown
        ? 'No connection to forgemap ui. A deletion may still be running. The terminal shows its result'
        : 'No connection to forgemap ui. If it has ended, start it again',
      { cause: 'connection' }
    );
  }
  if (!response.ok) throw new Error(value.error);
  return value;
}

const view = () => {
  const name = location.hash.slice(1);
  return Object.hasOwn(titles, name) ? name : 'repos';
};
const slug = (row) => `${row.owner}/${row.repo}`;
const qualified = (row) => `${row.forge}:${slug(row)}`;
const inForge = (row) => !$('forge').value || row.forge === $('forge').value;
const count = (n, one, many) => `${n} ${n === 1 ? one : many}`;
const repositories = (n) => count(n, 'repository', 'repositories');

function size(bytes) {
  if (bytes === null) return 'unknown size';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let unit = 0;
  for (; bytes >= 1024 && unit < units.length - 1; unit++) bytes /= 1024;
  return `${unit ? bytes.toFixed(1) : bytes} ${units[unit]}`;
}

const openWork = ({ status }) =>
  !status || status.dirty || status.ahead > 0 || status.stashes > 0;

function state(row) {
  if (row.error) return row.error;
  const { dirty, ahead, behind, stashes } = row.status;
  const parts = [];
  if (dirty) parts.push('uncommitted changes');
  if (ahead) parts.push(`${ahead} to push`);
  if (behind) parts.push(`${behind} to pull`);
  if (stashes) parts.push(count(stashes, 'stash', 'stashes'));
  if (ahead === null) parts.push('upstream unknown');
  if (row.locked) parts.push('locked');
  return parts.join(', ') || 'clean';
}

/**
 * A word of a command, only with characters that no shell reads in a special way.
 * A folder from disk can have any name, and people paste commands.
 */
function word(text, placeholder) {
  if (!/^[A-Za-z0-9._/:][A-Za-z0-9._/:@+ -]*$/.test(text)) return placeholder;
  return text.includes(' ') ? `"${text}"` : text;
}

function command() {
  if (action) return action;
  const forge = $('forge').value;
  const query = $('search').value.trim();
  const option = forge ? ` --forge ${word(forge, '<forge>')}` : '';
  if (view() === 'cleanup') return `forgemap cleanup --dry-run${option}`;
  if (view() === 'stats') return `forgemap stats${option}`;
  const search = query ? ` --query ${word(query, '<search>')}` : '';
  return `forgemap status --worktrees${option}${search}`;
}

function renderCheckouts() {
  const { rows } = data.repos;
  const shown = rows
    .map((row, index) => ({ row, index }))
    .filter(
      ({ row, index }) =>
        inForge(row) &&
        (!found || found.has(index)) &&
        (!$('open-work').checked || openWork(row))
    );
  if (!shown.some(({ index }) => index === selected)) selected = null;
  $('checkouts').replaceChildren(
    ...shown.map(({ row, index }) => {
      const button = el(
        'button',
        'row',
        el('span', 'name', row.main ? qualified(row) : row.folder),
        el('span', 'mono', row.status?.branch ?? row.branch ?? ''),
        el('span', openWork(row) ? 'bad' : 'muted', state(row)),
        el('span', 'muted', row.status?.lastCommit?.relativeDate ?? '')
      );
      button.type = 'button';
      button.dataset.index = index;
      button.setAttribute('aria-pressed', index === selected);
      button.onclick = () => {
        selected = index;
        action = '';
        render();
        $('checkouts').querySelector(`[data-index="${index}"]`).focus();
      };
      return el('li', row.main ? '' : 'worktree', button);
    })
  );
  if (!shown.length) {
    const none = rows.length ? 'No repository matches.' : 'No repositories.';
    $('checkouts').append(el('li', 'reason', none));
  }
  const row = rows[selected];
  $('details').hidden = !row;
  if (!row) return;
  $('name').textContent = row.main
    ? qualified(row)
    : `${row.folder}, a worktree of ${qualified(row)}`;
  $('path').textContent = row.path;
  $('state').textContent = state(row);
  const web = /^https?:\/\//.test(row.web ?? '');
  $('web').hidden = !web;
  if (web) $('web').href = row.web;
  else $('web').removeAttribute('href');
}

const candidates = () =>
  data.cleanup.candidates
    .map((row, index) => ({ row, index }))
    .filter(({ row }) => inForge(row));
const chosen = () => candidates().filter(({ index }) => checked.has(index));

/** The sum of some sizes, which says if it misses one. */
function total(sizes) {
  const known = sizes.filter((bytes) => bytes !== null);
  const sum = known.reduce((all, bytes) => all + bytes, 0);
  if (known.length === sizes.length) return size(sum);
  return known.length ? `${size(sum)} and an unknown size` : 'unknown size';
}

function renderDelete() {
  const rows = chosen();
  const shown = candidates().length;
  $('select').hidden = !shown;
  $('all').checked = shown > 0 && rows.length === shown;
  $('all').indeterminate = rows.length > 0 && rows.length < shown;
  $('delete').hidden = !shown;
  $('delete').disabled = deleting || !rows.length;
  $('delete').textContent = rows.length
    ? `Delete ${repositories(rows.length)}, ${total(rows.map(({ row }) => row.bytes))}`
    : 'Delete';
}

function renderCleanup() {
  const rows = candidates();
  $('candidates').replaceChildren(
    ...rows.map(({ row, index }) => {
      const box = el('input');
      box.type = 'checkbox';
      box.checked = checked.has(index);
      box.onchange = () => {
        if (box.checked) checked.add(index);
        else checked.delete(index);
        renderDelete();
      };
      return el(
        'li',
        '',
        el(
          'label',
          'row',
          box,
          el('span', 'name', qualified(row)),
          el('span', 'muted idle', `${row.idleDays} days idle`),
          el('span', 'size', size(row.bytes))
        )
      );
    })
  );
  if (!rows.length) {
    $('candidates').append(el('li', 'reason', 'Nothing to clean up.'));
  }
  renderDelete();
  const kept = data.cleanup.kept.filter(inForge);
  $('kept-area').hidden = !kept.length;
  $('kept').replaceChildren(
    ...kept.map((row) =>
      el(
        'li',
        'reason',
        el('div', 'name', qualified(row)),
        el('div', 'muted', row.reason)
      )
    )
  );
  const folders = data.cleanup.emptyFolders;
  $('folders-area').hidden = !folders.length || !rows.length;
  $('folders').replaceChildren(...folders.map((path) => el('li', '', path)));
}

function renderStats() {
  const forges = data.stats.forges.filter(inForge);
  const repos = forges.reduce((n, forge) => n + forge.repositories, 0);
  const complete = forges.every((forge) => forge.complete);
  const note = (total) => (total.complete ? '' : ' (incomplete)');
  $('total').textContent =
    `${repositories(repos)}, ${total(forges.map((forge) => forge.bytes))}${note({ complete })}`;
  const spaces = forges.flatMap((forge) => forge.namespaces);
  const largest = Math.max(1, ...spaces.map((space) => space.bytes));
  $('usage').replaceChildren(
    ...forges.map((forge) =>
      el(
        'div',
        'card',
        el('h2', '', `${forge.forge}, ${size(forge.bytes)}${note(forge)}`),
        ...forge.namespaces.map((space) => {
          const bar = el('div');
          bar.style.width = `${(100 * space.bytes) / largest}%`;
          const list = space.repos.map((repo) =>
            el(
              'li',
              '',
              el('span', '', repo.repo),
              el('span', 'size', repo.error ?? size(repo.bytes))
            )
          );
          const summary = el(
            'summary',
            '',
            el('span', 'size', size(space.bytes) + note(space)),
            el('span', 'name', space.owner),
            el('span', 'muted', ` ${repositories(space.repositories)}`),
            el('div', 'bar', bar)
          );
          return el('details', '', summary, el('ul', '', ...list));
        })
      )
    )
  );
}

function renderForges() {
  // All configured ones, so a forge stays selected without repositories.
  const names = data.repos.forges;
  const value = $('forge').value;
  const option = (name, label) => {
    const node = el('option', '', label);
    node.value = name;
    return node;
  };
  $('forge').replaceChildren(
    option('', 'All'),
    ...names.map((name) => option(name, name))
  );
  $('forge').value = names.includes(value) ? value : '';
}

function render() {
  const current = view();
  $('title').textContent = titles[current];
  document.title = `${titles[current]} - forgemap`;
  for (const name of Object.keys(titles)) {
    $(name).hidden = name !== current || !data[name];
    const link = document.querySelector(`nav a[href="#${name}"]`);
    if (name === current) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
  $('refresh').disabled = Boolean(loading[current] || deleting);
  $('message').className = errors[current] ? 'bad' : 'muted';
  const wait =
    current === 'cleanup'
      ? 'Checking idle repositories and their forges…'
      : 'Reading repositories…';
  $('message').textContent = loading[current] ? wait : (errors[current] ?? '');
  const problems = data[current]?.problems ?? [];
  const unreadable = data[current]?.unreadable ?? [];
  $('problems').replaceChildren(
    ...problems.map((text) => el('li', '', text)),
    ...unreadable.map((folder) =>
      el('li', '', `Cannot read ${folder.localPath}: ${folder.error}`)
    )
  );
  if (data.repos) {
    $('roots').textContent = data.repos.roots.join(', ');
    const projects = data.repos.rows.filter((row) => row.main && inForge(row));
    $('repos-count').textContent = projects.length;
    renderCheckouts();
  }
  if (data.cleanup) {
    $('cleanup-count').textContent = candidates().length;
    renderCleanup();
  }
  if (data.stats) renderStats();
  $('command').textContent = command();
}

async function load(name) {
  if (loading[name]) return;
  loading[name] = true;
  delete errors[name];
  if (name === 'cleanup') checked.clear();
  render();
  try {
    const value = await request(sources[name]);
    data[name] = value;
    if (name === 'cleanup') checked.clear();
    if (name === 'repos') {
      selected = null;
      found = null;
      renderForges();
    }
  } catch (error) {
    errors[name] = error.message;
  }
  loading[name] = false;
  render();
  if (name === 'repos' && $('search').value.trim()) await search();
}

/** The server ranks names, so the result is the one of `status --query`. */
async function search() {
  const query = $('search').value.trim();
  action = '';
  if (!query) {
    found = null;
    render();
    return;
  }
  if (!data.repos) return;
  const parameters = new URLSearchParams({ list: data.repos.list, query });
  try {
    const { rows } = await request(`/api/search?${parameters}`);
    if (query !== $('search').value.trim()) return;
    found = new Set(rows);
    delete errors.repos;
  } catch (error) {
    errors.repos = error.message;
  }
  render();
}

async function edit() {
  const row = data.repos.rows[selected];
  const name = row.main
    ? word(qualified(row), '<repository>')
    : word(`${qualified(row)}@${row.branch}`, '<worktree>');
  action = row.main
    ? `forgemap open --editor ${name}`
    : `forgemap cd ${name} && forgemap open --editor`;
  delete errors.repos;
  $('edit').disabled = true;
  render();
  try {
    await request('/api/open', { list: data.repos.list, row: selected });
  } catch (error) {
    errors.repos = error.message;
  }
  $('edit').disabled = false;
  render();
}

function ask() {
  const rows = chosen();
  $('question').textContent =
    `Delete the local copy of ${repositories(rows.length)}?`;
  $('confirmed').replaceChildren(
    ...rows.map(({ row }) =>
      el(
        'li',
        '',
        el('div', 'name', qualified(row)),
        el('div', 'mono muted', row.path)
      )
    )
  );
  $('confirm').returnValue = 'cancel';
  const { list } = data.cleanup;
  $('confirm').onclose = () => {
    if ($('confirm').returnValue !== 'delete') return;
    // Exactly the rows that the dialog named.
    remove({ list, confirmed: rows.map(({ index }) => index) });
  };
  $('confirm').showModal();
}

async function remove(body) {
  deleting = true;
  checked.clear();
  render();
  $('result').replaceChildren(el('p', '', 'Deleting…'));
  try {
    const { deleted, incomplete, kept } = await request('/api/delete', body);
    unknown = false;
    const list = (title, rows) => {
      const items = rows.map((row) =>
        el(
          'li',
          'reason',
          el('div', 'name', qualified(row)),
          el('div', 'bad', row.reason ?? '')
        )
      );
      return items.length
        ? [el('h2', '', title), el('ul', 'card', ...items)]
        : [];
    };
    $('result').replaceChildren(
      ...list('Deleted', deleted),
      ...list('Not completely deleted', incomplete),
      ...list('Not deleted', kept)
    );
  } catch (error) {
    if (error.cause === 'connection') unknown = true;
    $('result').replaceChildren(el('p', 'bad', error.message));
  }
  deleting = false;
  delete data.stats;
  await Promise.all([load('cleanup'), load('repos')]);
}

function show() {
  action = '';
  if (data[view()]) render();
  else load(view());
}

window.onhashchange = () => {
  show();
  $('title').focus();
};
$('refresh').onclick = () => {
  $('result').replaceChildren();
  load(view());
};
$('forge').onchange = () => {
  action = '';
  checked.clear();
  render();
};
$('search').oninput = search;
$('open-work').onchange = render;
$('edit').onclick = edit;
$('delete').onclick = ask;
$('all').onchange = () => {
  checked.clear();
  if ($('all').checked) candidates().forEach(({ index }) => checked.add(index));
  for (const box of $('candidates').querySelectorAll('input')) {
    box.checked = $('all').checked;
  }
  renderDelete();
};
$('web').onclick = () => {
  const name = word(qualified(data.repos.rows[selected]), '<repository>');
  action = `forgemap open --web ${name}`;
  render();
};
document.onkeydown = (event) => {
  const typing = event.target.matches('input, select, dialog *');
  if (event.key !== '/' || typing || view() !== 'repos') return;
  event.preventDefault();
  $('search').focus();
};

load('repos');
if (view() !== 'repos') load(view());
