/** Text for clips the server refused to accept, shown in Sync Details. */
export function refusedPushLabel(tooLarge: number, refused: number): string {
	const total = tooLarge + refused;
	if (total <= 0) return '';
	if (refused <= 0) {
		return tooLarge === 1
			? '1 clip is too large for the server'
			: `${tooLarge} clips are too large for the server`;
	}
	if (total === 1) return '1 clip was refused by the server';
	return `${total} clips were refused by the server`;
}
