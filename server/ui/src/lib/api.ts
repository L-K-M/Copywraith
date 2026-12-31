import type { EntryResponse, ListEntriesResponse, HealthResponse, AuthStatusResponse } from './types';
import { ApiError } from './errors';

let API_BASE = '/api';
const SESSION_KEY = 'copywraith_password';
const HTTP_UNAUTHORIZED = 401;
const DEFAULT_TIMEOUT_MS = 15_000;
const STATUS_TIMEOUT_MS = 10_000;
const AUTH_TIMEOUT_MS = 30_000;
const BLOB_TIMEOUT_MS = 60_000;

function normalizeBase(base: string): string {
	if (!base) return '/api';
	return base.endsWith('/') ? base.slice(0, -1) : base;
}

function apiUrl(path: string): string {
	const normalizedPath = path.startsWith('/') ? path : `/${path}`;
	return `${API_BASE}${normalizedPath}`;
}

function resolveBlobUrl(blobUrl: string): string {
	if (blobUrl.startsWith('/api/')) {
		const apiSuffix = blobUrl.slice('/api'.length);
		return `${normalizeBase(API_BASE)}${apiSuffix}`;
	}

	if (!blobUrl.startsWith('/') && !blobUrl.includes(':') && !blobUrl.startsWith('//')) {
		return apiUrl(blobUrl);
	}

	throw new ApiError('Invalid blob URL', { kind: 'http' });
}

function candidateApiBases(): string[] {
	const candidates = new Set<string>();

	// Default root API path for direct host:port access.
	candidates.add('/api');

	// Prefix-aware API path for reverse proxies serving Copywraith under a subpath.
	const path = typeof window !== 'undefined' ? window.location.pathname : '/';
	const trimmedPath = path.replace(/\/+$/, '');
	if (trimmedPath && trimmedPath !== '/') {
		const slashIdx = trimmedPath.lastIndexOf('/');
		const withoutFile = trimmedPath.endsWith('.html') && slashIdx >= 0
			? trimmedPath.slice(0, slashIdx)
			: trimmedPath;
		if (withoutFile && withoutFile !== '/') {
			candidates.add(`${withoutFile}/api`);
		}
	}

	return Array.from(candidates).map(normalizeBase);
}

// ---------------------------------------------------------------------------
// Session management
// ---------------------------------------------------------------------------

export function getSessionPassword(): string | null {
	return sessionStorage.getItem(SESSION_KEY);
}

export function setSessionPassword(password: string): void {
	sessionStorage.setItem(SESSION_KEY, password);
}

export function clearSession(): void {
	sessionStorage.removeItem(SESSION_KEY);
}

// ---------------------------------------------------------------------------
// Headers and requests
// ---------------------------------------------------------------------------

function buildHeaders(extra: Record<string, string> = {}): Record<string, string> {
	const h: Record<string, string> = { ...extra };
	const password = getSessionPassword();
	if (password) {
		h['Authorization'] = `Bearer ${password}`;
	}
	return h;
}

interface RequestOptions {
	/** Abort from the caller (for example when a newer search replaces this one). */
	signal?: AbortSignal;
	timeoutMs?: number;
}

/**
 * Fetch with a deadline and optional caller cancellation. A timeout throws a
 * timed-out ApiError; a caller abort rethrows the abort so stale requests can
 * be ignored; network failures keep their original error (mapped in the UI).
 */
async function request(path: string, init: RequestInit = {}, options: RequestOptions = {}): Promise<Response> {
	const { signal, timeoutMs = DEFAULT_TIMEOUT_MS } = options;
	const controller = new AbortController();
	let timedOut = false;
	let timer: ReturnType<typeof setTimeout> | undefined;

	const forwardAbort = () => controller.abort();
	if (signal) {
		if (signal.aborted) controller.abort();
		else signal.addEventListener('abort', forwardAbort, { once: true });
	}
	if (timeoutMs > 0) {
		timer = setTimeout(() => {
			timedOut = true;
			controller.abort();
		}, timeoutMs);
	}

	try {
		return await fetch(path, { ...init, signal: controller.signal });
	} catch (error) {
		if (timedOut) {
			throw new ApiError('The server took too long to answer. Check that it is running and try again.', {
				kind: 'timeout'
			});
		}
		throw error;
	} finally {
		if (timer) clearTimeout(timer);
		signal?.removeEventListener('abort', forwardAbort);
	}
}

async function readServerErrorMessage(resp: Response): Promise<string | null> {
	const contentType = (resp.headers.get('content-type') ?? '').toLowerCase();
	if (!contentType.includes('application/json')) return null;
	try {
		const data = await resp.json();
		if (data && typeof data.error === 'string' && data.error.trim()) return data.error.trim();
	} catch {
		// Fall through to the status-code message.
	}
	return null;
}

async function readAuthErrorMessage(resp: Response): Promise<string> {
	try {
		const data = await resp.json();
		if (data && typeof data.error === 'string' && data.error.trim()) return data.error.trim();
	} catch {
		// Fall through to the status-code message.
	}
	return `HTTP ${resp.status}`;
}

// ---------------------------------------------------------------------------
// Auth API
// ---------------------------------------------------------------------------

function isAuthStatus(value: unknown): value is AuthStatusResponse {
	if (!value || typeof value !== 'object') return false;
	const candidate = value as Record<string, unknown>;
	return typeof candidate.initialized === 'boolean' && typeof candidate.unlocked === 'boolean';
}

export async function fetchAuthStatus(): Promise<AuthStatusResponse> {
	let lastError: unknown = null;
	for (const base of candidateApiBases()) {
		const path = `${base}/auth/status`;
		let resp: Response;
		try {
			resp = await request(path, { cache: 'no-store' }, { timeoutMs: STATUS_TIMEOUT_MS });
		} catch (error) {
			lastError = error;
			continue;
		}

		if (!resp.ok) {
			lastError = new ApiError(`HTTP ${resp.status} from ${path}`, { status: resp.status, kind: 'http' });
			continue;
		}

		try {
			const data = await resp.json();
			if (!isAuthStatus(data)) {
				throw new Error('unexpected response shape');
			}
			API_BASE = normalizeBase(base);
			return data;
		} catch (_) {
			lastError = new ApiError(`The server answered with an unexpected response from ${path}.`, {
				kind: 'http'
			});
		}
	}

	if (lastError instanceof Error) throw lastError;
	throw new ApiError('Could not reach the auth status endpoint.', { kind: 'http' });
}

export async function setupPassword(password: string): Promise<void> {
	const resp = await request(
		apiUrl('/auth/setup'),
		{
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ password })
		},
		{ timeoutMs: AUTH_TIMEOUT_MS }
	);
	if (!resp.ok) {
		throw new ApiError(await readAuthErrorMessage(resp), { status: resp.status, kind: 'http' });
	}
	setSessionPassword(password);
}

export async function unlockServer(password: string): Promise<void> {
	const resp = await request(
		apiUrl('/auth/unlock'),
		{
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ password })
		},
		{ timeoutMs: AUTH_TIMEOUT_MS }
	);
	if (!resp.ok) {
		if (resp.status === 401) throw new ApiError('Incorrect password', { status: 401, kind: 'http' });
		throw new ApiError(await readAuthErrorMessage(resp), { status: resp.status, kind: 'http' });
	}
	setSessionPassword(password);
}

export async function lockServer(): Promise<void> {
	const headers = buildHeaders();
	// Clear before the request so a network error cannot leave the password in
	// the tab. Reloading must not silently return to the unlocked list.
	clearSession();
	const resp = await request(
		apiUrl('/auth/lock'),
		{ method: 'POST', headers },
		{ timeoutMs: STATUS_TIMEOUT_MS }
	);
	if (!resp.ok && resp.status !== 401) {
		throw new ApiError(`HTTP ${resp.status}`, { status: resp.status, kind: 'http' });
	}
}

export async function changePassword(oldPassword: string, newPassword: string): Promise<void> {
	const resp = await request(
		apiUrl('/auth/change-password'),
		{
			method: 'POST',
			headers: buildHeaders({ 'Content-Type': 'application/json' }),
			body: JSON.stringify({ old_password: oldPassword, new_password: newPassword })
		},
		{ timeoutMs: AUTH_TIMEOUT_MS }
	);
	if (!resp.ok) {
		if (resp.status === 401) {
			clearSession();
			throw new ApiError('Unauthorized', { status: 401, kind: 'unauthorized' });
		}
		throw new ApiError(await readAuthErrorMessage(resp), { status: resp.status, kind: 'http' });
	}
	setSessionPassword(newPassword);
}

// ---------------------------------------------------------------------------
// Data API
// ---------------------------------------------------------------------------

// Data endpoints share session expiry; auth and health use different policies.
async function requireDataResponse(resp: Response): Promise<void> {
	if (resp.status === HTTP_UNAUTHORIZED) {
		clearSession();
		throw new ApiError('Unauthorized', { status: 401, kind: 'unauthorized' });
	}

	if (!resp.ok) {
		const message = await readServerErrorMessage(resp);
		throw new ApiError(message ?? `HTTP ${resp.status}`, { status: resp.status, kind: 'http' });
	}
}

export async function fetchEntries(
	params: {
		limit?: number;
		offset?: number;
		search?: string;
		content_type?: string;
		starred_only?: boolean;
		before_updated_at?: string;
		before_id?: string;
	},
	options: { signal?: AbortSignal } = {}
): Promise<ListEntriesResponse> {
	const sp = new URLSearchParams();
	sp.set('limit', String(params.limit ?? 50));
	sp.set('offset', String(params.offset ?? 0));
	const search = params.search?.trim();
	if (search) sp.set('search', search);
	if (params.content_type) sp.set('content_type', params.content_type);
	if (params.starred_only) sp.set('starred_only', 'true');
	if (params.before_updated_at) sp.set('before_updated_at', params.before_updated_at);
	if (params.before_id) sp.set('before_id', params.before_id);

	const resp = await request(
		`${apiUrl('/entries')}?${sp}`,
		{ headers: buildHeaders() },
		{ signal: options.signal, timeoutMs: DEFAULT_TIMEOUT_MS }
	);
	await requireDataResponse(resp);
	return resp.json();
}

export async function fetchEntry(id: string): Promise<EntryResponse> {
	const resp = await request(apiUrl(`/entries/${id}`), { headers: buildHeaders() });
	await requireDataResponse(resp);
	return resp.json();
}

export async function toggleStar(id: string, starred: boolean): Promise<void> {
	const resp = await request(apiUrl(`/entries/${id}`), {
		method: 'PATCH',
		headers: buildHeaders({ 'Content-Type': 'application/json' }),
		body: JSON.stringify({ starred })
	});
	await requireDataResponse(resp);
}

export async function deleteEntry(id: string): Promise<void> {
	const resp = await request(apiUrl(`/entries/${id}`), {
		method: 'DELETE',
		headers: buildHeaders()
	});
	// Deleting an entry that is already gone is the outcome the caller wanted.
	if (resp.status === 404) return;
	await requireDataResponse(resp);
}

export async function fetchHealth(): Promise<HealthResponse> {
	const resp = await request(apiUrl('/health'), { headers: buildHeaders() }, { timeoutMs: STATUS_TIMEOUT_MS });
	if (!resp.ok) throw new ApiError(`HTTP ${resp.status}`, { status: resp.status, kind: 'http' });
	return resp.json();
}

export async function fetchBlob(blobUrl: string): Promise<Blob> {
	const resp = await request(
		resolveBlobUrl(blobUrl),
		{ headers: buildHeaders() },
		{ timeoutMs: BLOB_TIMEOUT_MS }
	);
	await requireDataResponse(resp);
	return resp.blob();
}

export async function fetchBlobObjectUrl(blobUrl: string): Promise<string> {
	const blob = await fetchBlob(blobUrl);
	return URL.createObjectURL(blob);
}
