// Project workspace files: the flat listing as a tree, and file API paths.

/** One file or folder from `GET /api/files/{project}`. */
export interface Entry {
	path: string;
	kind: 'file' | 'dir';
	size?: number;
	modified?: string;
}

export interface TreeNode {
	name: string;
	path: string;
	dir: boolean;
	size?: number;
	modified?: string;
	children: TreeNode[];
}

/**
 * The listing as a tree: folders first, then files, each by name (case-insensitive). Folders
 * that are only implied by a file's path are added.
 */
export function buildTree(entries: Entry[]): TreeNode[] {
	const root: TreeNode = { name: '', path: '', dir: true, children: [] };
	const dirs = new Map<string, TreeNode>([['', root]]);
	const dirOf = (path: string): TreeNode => {
		const have = dirs.get(path);
		if (have) return have;
		const at = path.lastIndexOf('/');
		const node: TreeNode = { name: path.slice(at + 1), path, dir: true, children: [] };
		dirOf(at < 0 ? '' : path.slice(0, at)).children.push(node);
		dirs.set(path, node);
		return node;
	};
	for (const e of entries) {
		const path = e.path.replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
		if (!path) continue;
		if (e.kind === 'dir') {
			dirOf(path);
			continue;
		}
		const at = path.lastIndexOf('/');
		dirOf(at < 0 ? '' : path.slice(0, at)).children.push({ name: path.slice(at + 1), path, dir: false, size: e.size, modified: e.modified, children: [] });
	}
	const sort = (n: TreeNode) => {
		n.children.sort((a, b) => Number(b.dir) - Number(a.dir) || a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
		n.children.forEach(sort);
	};
	sort(root);
	return root.children;
}

/** The rows on screen: every node whose folders are all open, with its depth. */
export function visibleRows(tree: TreeNode[], open: Set<string>, depth = 0): { node: TreeNode; depth: number }[] {
	return tree.flatMap((node) => [{ node, depth }, ...(node.dir && open.has(node.path) ? visibleRows(node.children, open, depth + 1) : [])]);
}

/** Every folder on the way to `path` (`a/b/c.md` → `a`, `a/b`), to open them. */
export function parents(path: string): string[] {
	const parts = path.split('/');
	return parts.slice(0, -1).map((_, i) => parts.slice(0, i + 1).join('/'));
}

/** `/api/files/{project}/{path}` with every segment encoded. */
export function fileUrl(project: string, path = ''): string {
	const segs = path.split('/').filter(Boolean).map(encodeURIComponent);
	return `/api/files/${encodeURIComponent(project)}${segs.length ? `/${segs.join('/')}` : ''}`;
}

const IMAGES: Record<string, string> = { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp', bmp: 'image/bmp', ico: 'image/x-icon' };

/** The image type for a file name, or null. SVG is left out: it is code, shown as text. */
export function imageType(path: string): string | null {
	return IMAGES[path.split('.').pop()?.toLowerCase() ?? ''] ?? null;
}

/** The workspace folder name for a project (as `agentsuite_core::slug`). */
export function slug(name: string): string {
	let out = '';
	for (const c of name.trim()) {
		if (/[A-Za-z0-9]/.test(c)) out += c.toLowerCase();
		else if (out && !out.endsWith('-')) out += '-';
	}
	return out.replace(/-+$/, '').slice(0, 48);
}
