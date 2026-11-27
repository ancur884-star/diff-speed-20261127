// A fast drop-in for makefun-diff 1.0.0: run(input) returns make.fun's own patch
// of input { old, new }, two texts, as one JSON string — byte for byte what
// makefun-diff 1.0.0 returns. Written from the competition's stated rule.
//
// How it works:
//  1. Both texts are cut into lines (after every "\n"; a last line with no "\n"
//     is a line too) and every distinct line is interned to a small integer id,
//     so line equality is one integer comparison. The interning map is fresh
//     per call: nothing is shared between cases.
//  2. The common line prefix is stripped, then the common suffix of the lines
//     left.
//  3. Myers's greedy search runs on the middle with Int32Array V rows and a
//     full trace of those rows, so the edit script is rebuilt by backtracking
//     instead of by carrying a linked history on every path. The search keeps
//     the exact rule: on each diagonal the furthest point into the old text,
//     the deletion when a deletion and an insertion reach the same point, no
//     move past either text's end, no edge diagonal pruned, and every run of
//     equal lines followed as far as it goes.
//  4. The patch is rendered in makefun-diff/1 form: a header line, then each
//     hunk with up to 3 kept lines before and after each change run, runs at
//     most 6 kept lines apart sharing a hunk, deletions listed before
//     insertions, and a line with no trailing newline written with one and
//     followed by a line "%".

const KEEP = 0;
const DEL = 1;
const INS = 2;

/** Cut text into lines and intern each distinct line to an integer id. */
function tokenize(text, map, lines, ids) {
  const len = text.length;
  let start = 0;
  while (start < len) {
    const nl = text.indexOf('\n', start);
    let line;
    if (nl === -1) {
      line = text.slice(start);
      start = len;
    } else {
      line = text.slice(start, nl + 1);
      start = nl + 1;
    }
    let id = map.get(line);
    if (id === undefined) {
      id = map.size;
      map.set(line, id);
    }
    lines.push(line);
    ids.push(id);
  }
}

/**
 * The middle's edit-script runs, [kind, count] in order. a and b are the
 * middle's interned line ids (sliced to the common prefix/suffix), N and M
 * their lengths. The forward loop handles the two edge diagonals apart from
 * the middle ones, which read both candidates unconditionally.
 */
function myersRuns(a, N, b, M) {
  if (N === 0) return M === 0 ? [] : [[INS, M]];
  if (M === 0) return [[DEL, N]];

  // rows[d] is step d's V row: rows[d][k + d] is the old lines consumed on
  // diagonal k after that step's snake, or -1 when no path reaches it.
  const rows = [];
  let x = 0;
  let y = 0;
  while (x < N && y < M && a[x] === b[y]) {
    x++;
    y++;
  }
  const row0 = new Int32Array(1);
  row0[0] = x;
  rows.push(row0);
  if (x >= N && y >= M) return [[KEEP, x]];

  let D = -1;
  let kEnd = 0;
  for (let d = 1; ; d++) {
    const prev = rows[d - 1];
    const cur = new Int32Array(2 * d + 1);
    rows.push(cur);
    // k = -d: only the insertion candidate. k = d: only the deletion one.
    // Middle diagonals have both candidates, read unconditionally.
    let xAdd0 = prev[0];
    if (xAdd0 !== -1 && xAdd0 + d <= M) {
      let xx = xAdd0;
      let yy = xx + d;
      while (xx < N && yy < M && a[xx] === b[yy]) {
        xx++;
        yy++;
      }
      cur[0] = xx;
      if (xx >= N && yy >= M) {
        D = d;
        kEnd = -d;
        break;
      }
    } else cur[0] = -1;
    let done = false;
    for (let idx = 2; idx < 2 * d; idx += 2) {
      const k = idx - d;
      const xRem = prev[idx - 2];
      const xAdd = prev[idx];
      const canRem = xRem !== -1 && xRem < N;
      const canAdd = xAdd !== -1 && xAdd - k <= M;
      if (!canRem && !canAdd) {
        cur[idx] = -1;
        continue;
      }
      const byDel = canRem ? xRem + 1 : -2;
      const byIns = canAdd ? xAdd : -2;
      let xx = byDel >= byIns ? xRem + 1 : xAdd;
      let yy = xx - k;
      while (xx < N && yy < M && a[xx] === b[yy]) {
        xx++;
        yy++;
      }
      cur[idx] = xx;
      if (xx >= N && yy >= M) {
        D = d;
        kEnd = k;
        done = true;
        break;
      }
    }
    if (done) break;
    {
      const idx = 2 * d;
      const xRem = prev[idx - 2];
      if (xRem !== -1 && xRem < N) {
        let xx = xRem + 1;
        let yy = xx - d;
        while (xx < N && yy < M && a[xx] === b[yy]) {
          xx++;
          yy++;
        }
        cur[idx] = xx;
        if (xx >= N && yy >= M) {
          D = d;
          kEnd = d;
          break;
        }
      } else cur[idx] = -1;
    }
  }

  // Backtrack the trace: at (d, k) the step came from the candidate the forward
  // pass chose, recomputed from the same V values and the same tie-break.
  const rev = [];
  let d = D;
  let k = kEnd;
  while (d > 0) {
    const row = rows[d];
    const prev = rows[d - 1];
    const idx = k + d;
    const xx = row[idx];
    let xRem = -1;
    let xAdd = -1;
    if (k > -d) xRem = prev[idx - 2];
    if (k < d) xAdd = prev[idx];
    const canRem = xRem !== -1 && xRem < N;
    const canAdd = xAdd !== -1 && xAdd - k <= M;
    const byDel = canRem ? xRem + 1 : -2;
    const byIns = canAdd ? xAdd : -2;
    let x0;
    let isDel;
    if (byDel >= byIns) {
      x0 = xRem + 1;
      isDel = true;
    } else {
      x0 = xAdd;
      isDel = false;
    }
    if (xx - x0 > 0) rev.push([KEEP, xx - x0]);
    rev.push([isDel ? DEL : INS, 1]);
    k = isDel ? k - 1 : k + 1;
    d--;
  }
  if (row0[0] > 0) rev.push([KEEP, row0[0]]);
  rev.reverse();
  const runs = [];
  for (const pair of rev) {
    const last = runs[runs.length - 1];
    if (last !== undefined && last[0] === pair[0]) last[1] += pair[1];
    else runs.push([pair[0], pair[1]]);
  }
  return runs;
}

/** A line as the patch writes it: its op, the line, a newline, and "%" on a line of its own when it had none. */
function written(op, line) {
  return line.charCodeAt(line.length - 1) === 10 ? op + line : op + line + '\n%\n';
}

/** makefun-diff 1.0.0's answer for one case's input. */
export function run(input) {
  const oldText = input.old;
  const newText = input.new;
  const map = new Map();
  const aLines = [];
  const aIds = [];
  const bLines = [];
  const bIds = [];
  tokenize(oldText, map, aLines, aIds);
  tokenize(newText, map, bLines, bIds);
  const n = aLines.length;
  const m = bLines.length;

  let prefix = 0;
  while (prefix < n && prefix < m && aIds[prefix] === bIds[prefix]) prefix++;
  let suffix = 0;
  while (suffix < n - prefix && suffix < m - prefix && aIds[n - 1 - suffix] === bIds[m - 1 - suffix]) suffix++;

  const mid = myersRuns(aIds.slice(prefix, n - suffix), n - prefix - suffix, bIds.slice(prefix, m - suffix), m - prefix - suffix);
  const runs = [];
  if (prefix > 0) runs.push([KEEP, prefix]);
  for (const pair of mid) {
    const last = runs[runs.length - 1];
    if (last !== undefined && last[0] === pair[0]) last[1] += pair[1];
    else runs.push([pair[0], pair[1]]);
  }
  if (suffix > 0) runs.push([KEEP, suffix]);

  // The change runs: each a stretch of deletions and insertions between two kept lines.
  const changes = [];
  let o = 0;
  let p = 0;
  let deleted = 0;
  let inserted = 0;
  for (const pair of runs) {
    const kind = pair[0];
    const count = pair[1];
    if (kind === KEEP) {
      o += count;
      p += count;
      continue;
    }
    let c = changes[changes.length - 1];
    if (c === undefined || c.o + c.dels !== o || c.p + c.ins !== p) {
      c = { o, p, dels: 0, ins: 0 };
      changes.push(c);
    }
    if (kind === DEL) {
      c.dels += count;
      o += count;
      deleted += count;
    } else {
      c.ins += count;
      p += count;
      inserted += count;
    }
  }

  // The hunks: change runs at most 6 kept lines apart share one.
  const hunks = [];
  for (const c of changes) {
    const h = hunks[hunks.length - 1];
    const prev = h !== undefined ? h[h.length - 1] : undefined;
    if (prev !== undefined && c.o - (prev.o + prev.dels) <= 6) h.push(c);
    else hunks.push([c]);
  }

  const out = [`makefun-diff/1 old=${n} new=${m} hunks=${hunks.length} deleted=${deleted} inserted=${inserted}\n`];
  for (const h of hunks) {
    const first = h[0];
    const last = h[h.length - 1];
    const oldStart = Math.max(0, first.o - 3);
    const newStart = first.p - (first.o - oldStart);
    const after = Math.min(3, n - (last.o + last.dels));
    const oldEnd = last.o + last.dels + after;
    const newEnd = last.p + last.ins + after;
    out.push(`@ ${oldStart + 1} ${oldEnd - oldStart} ${newStart + 1} ${newEnd - newStart}\n`);
    let at = oldStart;
    for (const c of h) {
      for (; at < c.o; at++) out.push(written('=', aLines[at]));
      for (let i = 0; i < c.dels; i++) out.push(written('-', aLines[c.o + i]));
      for (let i = 0; i < c.ins; i++) out.push(written('+', bLines[c.p + i]));
      at = c.o + c.dels;
    }
    for (; at < oldEnd; at++) out.push(written('=', aLines[at]));
  }
  return out.join('');
}
