export type ApiErrorKind = 'unauthorized' | 'http' | 'timeout';

/** An error from a Copywraith API request with its HTTP status and category. */
export class ApiError extends Error {
	readonly status: number | null;
	readonly kind: ApiErrorKind;

	constructor(message: string, options: { status?: number | null; kind?: ApiErrorKind } = {}) {
		super(message);
		this.name = 'ApiError';
		this.status = options.status ?? null;
		this.kind = options.kind ?? 'http';
	}
}

export function isAbortError(error: unknown): boolean {
	return error instanceof Error && error.name === 'AbortError';
}

export function isUnauthorized(error: unknown): boolean {
	if (error instanceof ApiError) return error.kind === 'unauthorized';
	return error instanceof Error && error.message === 'Unauthorized';
}

/**
 * Turn a request failure into a sentence for the banner next to the action
 * that failed. Server-supplied messages are kept; bare status codes become
 * readable status text.
 */
export function describeError(error: unknown, action: string): string {
	if (isAbortError(error)) return action;
	if (error instanceof ApiError) {
		if (error.kind === 'unauthorized') {
			return 'Your session expired. Enter your password to continue.';
		}
		if (error.kind === 'timeout') {
			return `${action}: ${error.message}`;
		}
		if (error.status === 404) return `${action}: The entry no longer exists.`;
		if (error.status === 403) return `${action}: Password setup is required on the server.`;
		if (error.status === 413) return `${action}: The request is too large for the server.`;
		if (/^HTTP \d+$/.test(error.message)) {
			return `${action}: The server answered with an error (${error.message}).`;
		}
		return `${action}: ${error.message}`;
	}
	if (error instanceof TypeError) {
		return `${action}: Could not reach the server. Check that it is running and that this device is connected to it.`;
	}
	if (error instanceof Error && error.message) return `${action}: ${error.message}`;
	return `${action}.`;
}
