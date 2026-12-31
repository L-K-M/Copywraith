import { describe, expect, it } from 'vitest';
import { ApiError, describeError, isAbortError, isUnauthorized } from './errors';

describe('describeError', () => {
	it('maps network failures to an actionable message', () => {
		expect(describeError(new TypeError('Failed to fetch'), "Couldn't load entries")).toBe(
			"Couldn't load entries: Could not reach the server. Check that it is running and that this device is connected to it."
		);
	});

	it('reports a timeout in words', () => {
		const error = new ApiError('The server took too long to answer. Check that it is running and try again.', {
			kind: 'timeout'
		});
		expect(describeError(error, "Couldn't load entries")).toContain('The server took too long to answer.');
	});

	it('keeps a server message and explains bare status codes', () => {
		expect(describeError(new ApiError('Entry is too large', { status: 400 }), "Couldn't save")).toBe(
			"Couldn't save: Entry is too large"
		);
		expect(describeError(new ApiError('HTTP 500', { status: 500 }), "Couldn't load entries")).toBe(
			"Couldn't load entries: The server answered with an error (HTTP 500)."
		);
		expect(describeError(new ApiError('HTTP 404', { status: 404 }), "Couldn't delete entry")).toBe(
			"Couldn't delete entry: The entry no longer exists."
		);
		expect(describeError(new ApiError('HTTP 403', { status: 403 }), "Couldn't load entries")).toBe(
			"Couldn't load entries: Password setup is required on the server."
		);
	});

	it('identifies session expiry and aborts', () => {
		expect(isUnauthorized(new ApiError('Unauthorized', { status: 401, kind: 'unauthorized' }))).toBe(true);
		expect(isUnauthorized(new ApiError('HTTP 500', { status: 500 }))).toBe(false);
		const abort = new DOMException('Aborted', 'AbortError');
		expect(isAbortError(abort)).toBe(true);
		expect(describeError(new ApiError('Unauthorized', { status: 401, kind: 'unauthorized' }), 'x')).toBe(
			'Your session expired. Enter your password to continue.'
		);
	});
});
