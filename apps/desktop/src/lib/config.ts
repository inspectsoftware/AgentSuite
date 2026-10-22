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
