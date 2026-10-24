// Reads and edits single keys of config.toml as text, so the file's comments and layout survive
// the Settings form. Only the scalar keys the form edits are handled (strings, numbers).

const SECTION = /^\s*\[([^\]]+)\]\s*(#.*)?$/;

function keyLine(key: string): RegExp {
	return new RegExp(`^(\\s*${key.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*=\\s*)(.*)$`);
}

/** The value part of `key = value  # comment`: a quoted string up to its closing quote, else up to `#`. */
function valueOf(rest: string): string {
	const r = rest.trimStart();
	if (r.startsWith('"')) {
		for (let i = 1; i < r.length; i++) {
			if (r[i] === '\\') i++;
			else if (r[i] === '"') return r.slice(0, i + 1);
		}
		return r;
	}
	return r.split('#')[0].trim();
}

/** The raw TOML value of `[section] key`, or `null` when it is not set. */
export function readKey(text: string, section: string, key: string): string | null {
	let cur = '';
	const re = keyLine(key);
	for (const line of text.split(/\r?\n/)) {
		const s = SECTION.exec(line);
		if (s) cur = s[1].trim();
		else if (cur === section) {
			const m = re.exec(line);
			if (m) return valueOf(m[2]);
		}
	}
	return null;
}

/** A TOML value as a JS string or number (`"x"` → `x`, `600` → 600). */
export function parseValue(raw: string | null): string | number | null {
	if (raw === null) return null;
	if (raw.startsWith('"')) {
		try {
			return JSON.parse(raw);
		} catch {
			return raw.slice(1, -1);
		}
	}
	const n = Number(raw);
	return Number.isFinite(n) ? n : raw;
}

/** A JS string or number as a TOML value. */
export function tomlValue(v: string | number): string {
	return typeof v === 'number' ? String(Math.trunc(v)) : JSON.stringify(v);
}

/** `text` with `[section] key` set to `value` (raw TOML). Keeps everything else; adds the key, or the section, when missing. */
export function setKey(text: string, section: string, key: string, value: string): string {
	const nl = text.includes('\r\n') ? '\r\n' : '\n';
	const lines = text.split(/\r?\n/);
	const re = keyLine(key);
	let cur = '';
	let sectionAt = -1;
	let lastInSection = -1;
	for (let i = 0; i < lines.length; i++) {
		const s = SECTION.exec(lines[i]);
		if (s) {
			cur = s[1].trim();
			if (cur === section) sectionAt = lastInSection = i;
			continue;
		}
		if (cur !== section) continue;
		const m = re.exec(lines[i]);
		if (m) {
			const old = valueOf(m[2]);
			lines[i] = m[1] + value + m[2].trimStart().slice(old.length);
			return lines.join(nl);
		}
		if (lines[i].trim() && !lines[i].trim().startsWith('#')) lastInSection = i;
	}
	if (sectionAt >= 0) {
		lines.splice(lastInSection + 1, 0, `${key} = ${value}`);
		return lines.join(nl);
	}
	while (lines.length && lines[lines.length - 1] === '') lines.pop();
	return [...lines, '', `[${section}]`, `${key} = ${value}`, ''].join(nl);
}

/**
 * Where `[section] key`'s value spans the text: the value may run over several lines when it
 * is an array (`folders = [\n 'a',\n]`). Brackets inside strings and comments do not count.
 */
function arraySpan(lines: string[], section: string, key: string): { at: number; end: number; prefix: string; raw: string } | null {
	const re = keyLine(key);
	let cur = '';
	for (let i = 0; i < lines.length; i++) {
		const s = SECTION.exec(lines[i]);
		if (s) {
			cur = s[1].trim();
			continue;
		}
		const m = cur === section ? re.exec(lines[i]) : null;
		if (!m) continue;
		let depth = 0;
		let raw = '';
		for (let j = i; j < lines.length; j++) {
			const line = j === i ? m[2] : lines[j];
			let quote = '';
			for (let k = 0; k < line.length; k++) {
				const c = line[k];
				if (quote) {
					if (quote === '"' && c === '\\') k++;
					else if (c === quote) quote = '';
				} else if (c === '"' || c === "'") quote = c;
				else if (c === '#') break;
				else if (c === '[') depth++;
				else if (c === ']') depth--;
			}
			raw += (j === i ? '' : '\n') + line;
			if (depth <= 0) return { at: i, end: j, prefix: m[1], raw };
		}
		return { at: i, end: lines.length - 1, prefix: m[1], raw };
	}
	return null;
}

/** The strings of a TOML array (basic `"…"` and literal `'…'` strings); null when it is no array. */
export function parseArray(raw: string | null): string[] | null {
	if (raw === null || !raw.trimStart().startsWith('[')) return null;
	const out: string[] = [];
	const re = /"((?:[^"\\]|\\.)*)"|'([^']*)'|#[^\n]*/g;
	for (const m of raw.matchAll(re)) {
		if (m[1] !== undefined) {
			try {
				out.push(JSON.parse(`"${m[1]}"`));
			} catch {
				out.push(m[1]);
			}
		} else if (m[2] !== undefined) out.push(m[2]);
	}
	return out;
}

/** `[section] key` as a list of strings (an array over one or many lines), or null when unset. */
export function readArray(text: string, section: string, key: string): string[] | null {
	const span = arraySpan(text.split(/\r?\n/), section, key);
	return span ? parseArray(span.raw) : null;
}

/** `text` with `[section] key` set to the array `values` on one line; everything else kept. */
export function setArray(text: string, section: string, key: string, values: string[]): string {
	const value = `[${values.map((v) => JSON.stringify(v)).join(', ')}]`;
	const nl = text.includes('\r\n') ? '\r\n' : '\n';
	const lines = text.split(/\r?\n/);
	const span = arraySpan(lines, section, key);
	if (!span) return setKey(text, section, key, value);
	lines.splice(span.at, span.end - span.at + 1, span.prefix + value);
	return lines.join(nl);
}
