/**
 * Copy text after an explicit button press. Uses the async Clipboard API in
 * secure contexts and falls back to a temporary selection for plain HTTP
 * LAN/VPN origins where navigator.clipboard is unavailable.
 */
export async function copyText(text: string): Promise<void> {
	const clipboard = typeof navigator !== 'undefined' ? navigator.clipboard : undefined;
	if (clipboard && typeof clipboard.writeText === 'function') {
		try {
			await clipboard.writeText(text);
			return;
		} catch {
			// Permission policy or insecure context: try the selection fallback.
		}
	}

	if (typeof document === 'undefined') {
		throw new Error('Copying is not available in this browser.');
	}

	const area = document.createElement('textarea');
	area.value = text;
	area.setAttribute('readonly', '');
	area.style.position = 'fixed';
	area.style.top = '0';
	area.style.left = '0';
	area.style.opacity = '0';
	document.body.appendChild(area);
	area.select();
	try {
		const copied = document.execCommand('copy');
		if (!copied) throw new Error('The browser refused to copy the text.');
	} finally {
		area.remove();
	}
}
