import { describe, expect, it } from 'vitest';
import { parseArray, readArray, readKey, setArray } from './config';

describe('watched folders in config.toml', () => {
	const toml = String.raw`[watcher]
# Folders to watch
folders = ['C:\Users\me\Downloads', "D:\\Inbox [old]"] # two

[limits]
writes_per_minute = 60`;

	it('reads literal and basic strings, on one line or many', () => {
		expect(readArray(toml, 'watcher', 'folders')).toEqual([String.raw`C:\Users\me\Downloads`, String.raw`D:\Inbox [old]`]);
		expect(readArray(`[watcher]\nfolders = [\n  "a", # first\n  'b',\n]\n[x]\ny = 1`, 'watcher', 'folders')).toEqual(['a', 'b']);
		expect(readArray('[watcher]\nfolders = []', 'watcher', 'folders')).toEqual([]);
		expect(readArray('[other]\nfolders = ["a"]', 'watcher', 'folders')).toBeNull();
		expect(parseArray('"x"')).toBeNull();
	});

	it('writes the array back on one line and keeps the rest', () => {
		const out = setArray(toml, 'watcher', 'folders', [String.raw`E:\new`]);
		expect(readArray(out, 'watcher', 'folders')).toEqual([String.raw`E:\new`]);
		expect(out).toContain('# Folders to watch');
		expect(readKey(out, 'limits', 'writes_per_minute')).toBe('60');
		const multi = setArray(`[watcher]\nfolders = [\n  "a",\n  "b",\n]\n\n[x]\ny = 1\n`, 'watcher', 'folders', []);
		expect(multi).toBe(`[watcher]\nfolders = []\n\n[x]\ny = 1\n`);
		expect(readArray(setArray('[limits]\nwrites_per_minute = 60\n', 'watcher', 'folders', ['a']), 'watcher', 'folders')).toEqual(['a']);
	});
});
