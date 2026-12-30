import { afterEach, describe, expect, it, vi } from 'vitest';
import { copyText } from './clipboard';

afterEach(() => vi.unstubAllGlobals());

describe('copyText', () => {
	it('uses the Clipboard API when available', async () => {
		const writeText = vi.fn().mockResolvedValue(undefined);
		vi.stubGlobal('navigator', { clipboard: { writeText } });
		await copyText('an invented address');
		expect(writeText).toHaveBeenCalledWith('an invented address');
	});

	it('reports when the browser cannot copy at all', async () => {
		vi.stubGlobal('navigator', {});
		await expect(copyText('text')).rejects.toThrow('Copying is not available in this browser.');
	});
});
