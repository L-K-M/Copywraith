/// Returns an error message if the URL is malformed, or null if it is valid.
/// An empty string is valid and means "not configured".
export function validateServerUrl(raw: string): string | null {
	const trimmed = raw.trim();
	if (trimmed === '') {
		return null;
	}

	let parsed: URL;
	try {
		parsed = new URL(trimmed);
	} catch {
		return 'Enter a full URL, e.g. http://192.168.1.5:3742';
	}

	if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
		return 'URL must start with http:// or https://';
	}
	if (!parsed.hostname) {
		return 'URL is missing a host name.';
	}
	if (parsed.username || parsed.password) {
		return 'Server URLs cannot contain a username or password. Use the Server Password field instead.';
	}
	return null;
}
