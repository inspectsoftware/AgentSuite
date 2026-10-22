/** localStorage that never throws (private windows, blocked storage). */
export const store = {
	get(key: string): string | null {
		try {
			return localStorage.getItem(key);
		} catch {
			return null;
		}
	},
	set(key: string, value: string): void {
		try {
			localStorage.setItem(key, value);
		} catch {
			// Preferences are a convenience; the app works without them.
		}
	}
};
