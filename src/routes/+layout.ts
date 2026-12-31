import { TauriService } from '#lib/tauri.ts';
import { platform } from '#lib/util/platform.ts';

export const ssr = false;

/**
 * Resolve the platform before the page mounts.
 *
 * The store starts empty, so the first frames of a cold Android start rendered
 * the desktop shell (title bar buttons, Pause, resize handles, "Filter
 * clipboard...") until the invoke answered. Awaiting it here keeps every
 * component on the right shell from its first render.
 */
export async function load() {
	try {
		platform.set(await TauriService.getPlatform());
	} catch {
		platform.set('');
	}
}
