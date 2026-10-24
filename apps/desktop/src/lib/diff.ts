// Word and line diffs for version history and file versions (Myers' O(ND) algorithm).

/** A run of the edit script: kept, added (only in the newer text) or deleted (only in the older). */
export interface Seg {
	op: 'eq' | 'add' | 'del';
	text: string;
}

/** Words, runs of whitespace, and single other characters; joined back they give the text. */
export function tokens(s: string): string[] {
	return s.match(/\s+|[\p{L}\p{N}_]+|[^\s\p{L}\p{N}_]/gu) ?? [];
}

/** Lines with their `\n`, so joined back they give the text. */
export function lines(s: string): string[] {
	return s.match(/[^\n]*\n|[^\n]+$/g) ?? [];
}

type Op = [Seg['op'], string];

/**
 * The shortest edit script from `a` to `b`, or null when it needs more than `maxD` edits.
 * Keeps only the band of each step's diagonals, so memory is O(D²), not O(D·(N+M)).
 */
function myers(a: string[], b: string[], maxD: number): Op[] | null {
	const n = a.length;
	const m = b.length;
	const max = n + m;
	const off = max + 1;
	const v = new Int32Array(2 * max + 3);
	const trace: Int32Array[] = [];
	for (let d = 0; d <= Math.min(max, maxD); d++) {
		// v as it was after step d-1, for diagonals -d-1..d+1 (index k + d + 1).
		trace.push(v.slice(off - d - 1, off + d + 2));
		for (let k = -d; k <= d; k += 2) {
			let x = k === -d || (k !== d && v[off + k - 1] < v[off + k + 1]) ? v[off + k + 1] : v[off + k - 1] + 1;
			let y = x - k;
			while (x < n && y < m && a[x] === b[y]) {
				x++;
				y++;
			}
			v[off + k] = x;
			if (x >= n && y >= m) return backtrack(a, b, trace, d);
		}
	}
	return null;
}

function backtrack(a: string[], b: string[], trace: Int32Array[], dEnd: number): Op[] {
	const ops: Op[] = [];
	let x = a.length;
	let y = b.length;
	for (let d = dEnd; d > 0; d--) {
		const t = trace[d];
		const at = (k: number) => t[k + d + 1];
		const k = x - y;
		const prevK = k === -d || (k !== d && at(k - 1) < at(k + 1)) ? k + 1 : k - 1;
		const prevX = at(prevK);
		const prevY = prevX - prevK;
		while (x > prevX && y > prevY) {
			ops.push(['eq', a[--x]]);
			y--;
		}
		if (x === prevX) ops.push(['add', b[--y]]);
		else ops.push(['del', a[--x]]);
	}
	while (x > 0 && y > 0) {
		ops.push(['eq', a[--x]]);
		y--;
	}
	return ops.reverse();
}

/** Consecutive ops of one kind as one segment. */
function merge(ops: Op[]): Seg[] {
	const out: Seg[] = [];
	for (const [op, text] of ops) {
		const last = out[out.length - 1];
		if (last?.op === op) last.text += text;
		else if (text) out.push({ op, text });
	}
	return out;
}

/**
 * The diff of two token lists as segments. The common start and end are cut first (most edits
 * are local); past `maxD` edits the middle is shown as one deletion and one addition.
 */
export function diff(a: string[], b: string[], maxD = 1200): Seg[] {
	let start = 0;
	while (start < a.length && start < b.length && a[start] === b[start]) start++;
	let end = 0;
	while (end < a.length - start && end < b.length - start && a[a.length - 1 - end] === b[b.length - 1 - end]) end++;
	const midA = a.slice(start, a.length - end);
	const midB = b.slice(start, b.length - end);
	const mid: Op[] = myers(midA, midB, maxD) ?? [...midA.map((t): Op => ['del', t]), ...midB.map((t): Op => ['add', t])];
	return merge([...a.slice(0, start).map((t): Op => ['eq', t]), ...mid, ...a.slice(a.length - end).map((t): Op => ['eq', t])]);
}

/** Word diff of two texts. */
export function wordDiff(a: string, b: string): Seg[] {
	return diff(tokens(a), tokens(b));
}

/** One row of a line diff, with its line numbers in the older (`a`) and newer (`b`) text. */
export interface LineRow {
	op: Seg['op'];
	text: string;
	a: number | null;
	b: number | null;
}

/** Line diff of two texts, one row per line. */
export function lineDiff(a: string, b: string): LineRow[] {
	const rows: LineRow[] = [];
	let na = 0;
	let nb = 0;
	for (const s of diff(lines(a), lines(b), 2000)) {
		for (const text of lines(s.text)) {
			const row: LineRow = { op: s.op, text: text.replace(/\n$/, ''), a: null, b: null };
			if (s.op !== 'add') row.a = ++na;
			if (s.op !== 'del') row.b = ++nb;
			rows.push(row);
		}
	}
	return rows;
}

/** The older side (kept + deleted) and the newer side (kept + added) of a diff, for side by side. */
export function sides(segs: Seg[]): { before: Seg[]; after: Seg[] } {
	return { before: segs.filter((s) => s.op !== 'add'), after: segs.filter((s) => s.op !== 'del') };
}

/** A version field as text for diffing: strings as they are, lists joined, yes/no, the rest as JSON. */
export function fieldText(v: unknown): string {
	if (v === null || v === undefined) return '';
	if (typeof v === 'string') return v;
	if (typeof v === 'boolean') return v ? 'yes' : 'no';
	if (Array.isArray(v)) return v.map(String).join(', ');
	return typeof v === 'object' ? JSON.stringify(v) : String(v);
}

/** The fields whose text differs between two versions, in `fields` order. */
export function changedFields(before: Record<string, unknown>, after: Record<string, unknown>, fields: string[]): { field: string; segs: Seg[] }[] {
	// Stored versions keep flags as SQLite's 0/1; the live row has true/false.
	const text = (v: unknown, other: unknown) => fieldText(typeof other === 'boolean' && (v === 0 || v === 1) ? v === 1 : v);
	return fields
		.map((f) => ({ f, a: text(before[f], after[f]), b: text(after[f], before[f]) }))
		.filter((x) => x.a !== x.b)
		.map(({ f, a, b }) => ({ field: f, segs: wordDiff(a, b) }));
}
