export interface ClipboardFlavors {
	text_plain?: string | null;
	text_html?: string | null;
	text_rtf?: string | null;
	file_list?: string[] | null;
}

export interface EntryResponse {
	id: string;
	content_type: string;
	text_content: string | null;
	flavors?: ClipboardFlavors | null;
	blob_hash: string | null;
	blob_size: number | null;
	source_app: string | null;
	starred: boolean;
	sensitive: boolean;
	/** The server could not decrypt this row (for example a damaged key). */
	unreadable?: boolean;
	created_at: string;
	updated_at: string;
	blob_url: string | null;
}

export interface ListEntriesResponse {
	entries: EntryResponse[];
	total: number;
	has_more: boolean;
}

export interface HealthResponse {
	status: string;
	version: string;
	entries_count?: number;
}

export interface AuthStatusResponse {
	initialized: boolean;
	unlocked: boolean;
}
