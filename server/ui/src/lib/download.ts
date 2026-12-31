import type { EntryResponse } from './types';

const MIME_BY_EXTENSION: Record<string, string> = {
	txt: 'text/plain',
	md: 'text/markdown',
	html: 'text/html',
	htm: 'text/html',
	rtf: 'application/rtf',
	csv: 'text/csv',
	json: 'application/json',
	xml: 'application/xml',
	pdf: 'application/pdf',
	png: 'image/png',
	jpg: 'image/jpeg',
	jpeg: 'image/jpeg',
	gif: 'image/gif',
	webp: 'image/webp',
	bmp: 'image/bmp',
	svg: 'image/svg+xml',
	zip: 'application/zip',
	gz: 'application/gzip',
	tar: 'application/x-tar',
	mp3: 'audio/mpeg',
	wav: 'audio/wav',
	mp4: 'video/mp4',
	mov: 'video/quicktime'
};

const EXTENSION_BY_MIME: Record<string, string> = {
	'image/png': 'png',
	'image/jpeg': 'jpg',
	'image/gif': 'gif',
	'image/webp': 'webp',
	'image/bmp': 'bmp'
};

function idPrefix(entry: EntryResponse): string {
	return entry.id.substring(0, 8);
}

function extensionOf(filename: string): string {
	const dot = filename.lastIndexOf('.');
	if (dot < 0 || dot === filename.length - 1) return '';
	return filename.slice(dot + 1).toLowerCase();
}

export function extensionFromMime(mimeType: string): string {
	return EXTENSION_BY_MIME[mimeType.toLowerCase()] ?? 'png';
}

export function mimeFromFilename(filename: string): string | null {
	return MIME_BY_EXTENSION[extensionOf(filename)] ?? null;
}

export function basename(path: string): string {
	const trimmed = path.replace(/[\\/]+$/, '');
	const parts = trimmed.split(/[\\/]/);
	return parts[parts.length - 1] ?? '';
}

function safeFilename(name: string): string {
	const cleaned = name
		.replace(/[\u0000-\u001f\u007f<>:"|?*]/g, '_')
		.trim()
		.replace(/^\.+/, '');
	return cleaned.slice(0, 180);
}

/** Text whose mask the server sent instead of the original content. */
export function hasMaskedSensitiveText(entry: EntryResponse): boolean {
	return entry.sensitive && !entry.blob_url;
}

export function canDownloadEntry(entry: EntryResponse): boolean {
	if (hasMaskedSensitiveText(entry)) return false;
	if (entry.blob_url) return true;
	return textDownloadSpec(entry) !== null;
}

export function textDownloadSpec(entry: EntryResponse): { filename: string; mime: string; text: string } | null {
	if (hasMaskedSensitiveText(entry)) return null;
	const html = entry.flavors?.text_html ?? (entry.content_type === 'html' ? entry.text_content : null);
	const rtf = entry.flavors?.text_rtf ?? (entry.content_type === 'rtf' ? entry.text_content : null);
	const plain = entry.flavors?.text_plain ?? entry.text_content;
	const payload = html ?? rtf ?? plain;
	if (payload == null || payload.length === 0) return null;
	const ext = html ? 'html' : rtf ? 'rtf' : 'txt';
	const mime = html ? 'text/html' : rtf ? 'application/rtf' : 'text/plain';
	return { filename: `clipboard-${idPrefix(entry)}.${ext}`, mime, text: payload };
}

function fileCandidates(entry: EntryResponse): string[] {
	if (entry.flavors?.file_list?.length) return entry.flavors.file_list;
	if (entry.content_type === 'file' && entry.text_content) {
		return entry.text_content.split('\n').filter((line) => line.trim().length > 0);
	}
	return [];
}

function usableFileName(candidate: string, sensitive: boolean): string | null {
	const raw = basename(candidate);
	if (sensitive && (raw.includes('*') || raw.startsWith('ENC:'))) return null;
	const name = safeFilename(raw);
	return name || null;
}

export function blobFilename(entry: EntryResponse, blobType: string): string {
	if (entry.content_type === 'file') {
		for (const candidate of fileCandidates(entry)) {
			const name = usableFileName(candidate, entry.sensitive);
			if (name) return name;
		}
		return `clipboard-${idPrefix(entry)}.bin`;
	}
	if (entry.content_type === 'image') {
		return `clipboard-${idPrefix(entry)}.${extensionFromMime(blobType)}`;
	}
	return `clipboard-${idPrefix(entry)}.bin`;
}

function mimeForBlob(entry: EntryResponse, blobType: string, filename: string): string {
	if (blobType && blobType !== 'application/octet-stream') return blobType;
	if (entry.content_type === 'image') {
		return mimeFromFilename(filename) ?? 'image/png';
	}
	return mimeFromFilename(filename) ?? 'application/octet-stream';
}

export interface DownloadPlan {
	filename: string;
	blob: Blob;
}

/**
 * Build the file saved by Download. Blob entries (images and files) fetch the
 * immutable blob bytes; text entries serialize the richest available flavor.
 */
export async function buildDownloadPlan(
	entry: EntryResponse,
	fetchBlob: (blobUrl: string) => Promise<Blob>
): Promise<DownloadPlan> {
	if (hasMaskedSensitiveText(entry)) {
		throw new Error('Sensitive entries are masked and cannot be downloaded.');
	}

	if (entry.blob_url) {
		const blob = await fetchBlob(entry.blob_url);
		const filename = blobFilename(entry, blob.type);
		const mime = mimeForBlob(entry, blob.type, filename);
		return {
			filename,
			blob: mime === blob.type ? blob : new Blob([blob], { type: mime })
		};
	}

	const spec = textDownloadSpec(entry);
	if (!spec) throw new Error('This entry has no downloadable content.');
	return { filename: spec.filename, blob: new Blob([spec.text], { type: spec.mime }) };
}
