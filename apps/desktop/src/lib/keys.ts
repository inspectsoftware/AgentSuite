/** ↑/↓ (and Home/End) move focus between the `selector` elements inside the list that got the key. */
export function arrowNav(e: KeyboardEvent, selector: string): void {
	if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
	const items = [...(e.currentTarget as HTMLElement).querySelectorAll<HTMLElement>(selector)];
	if (!items.length) return;
	const at = items.indexOf(document.activeElement as HTMLElement);
	const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : Math.max(0, Math.min(items.length - 1, at + (e.key === 'ArrowDown' ? 1 : -1)));
	e.preventDefault();
	items[next].focus();
}

