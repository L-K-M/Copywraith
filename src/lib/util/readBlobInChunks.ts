/**
 * Read a Blob as UTF-8 text in slices, decoding with one streaming decoder so
 * multi-byte characters that cross a slice boundary stay intact.
 *
 * The callback runs in order for each piece and may return a promise. Invalid
 * UTF-8 rejects with a message the import dialog can show.
 */
export async function readBlobInChunks(
	blob: Blob,
	chunkSize: number,
	onChunk: (text: string) => void | Promise<void>
): Promise<void> {
	if (!Number.isFinite(chunkSize) || chunkSize <= 0) {
		throw new Error('Chunk size must be a positive number');
	}
	const size = Math.max(1, Math.floor(chunkSize));
	const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
	const decode = async (bytes: ArrayBuffer, stream: boolean): Promise<string> => {
		try {
			return decoder.decode(bytes, { stream });
		} catch {
			throw new Error('The selected file is not valid UTF-8 text.');
		}
	};

	for (let offset = 0; offset < blob.size; offset += size) {
		const text = await decode(await blob.slice(offset, offset + size).arrayBuffer(), true);
		if (text.length > 0) {
			await onChunk(text);
		}
	}
	const rest = await decode(new ArrayBuffer(0), false);
	if (rest.length > 0) {
		await onChunk(rest);
	}
}
