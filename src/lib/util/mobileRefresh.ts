export type MobileRefreshSource = 'open' | 'focus' | 'shizuku';
export type MobileRefreshPlan = 'full' | 'local' | 'skip';

/**
 * A phone focus event after a refresh finished within this window is treated
 * as a spurious focus change (keyboard, dialog, notification shade) and only
 * runs the local capture/import steps, not a full push and pull. The backend
 * sync loop still syncs every 5 s while the app is alive.
 */
export const FOCUS_FULL_SYNC_COOLDOWN_MS = 5_000;

export interface MobileRefreshState {
  inFlight: boolean;
  lastFinishedAt: number | null;
  now: number;
}

export function planMobileRefresh(
  source: MobileRefreshSource,
  state: MobileRefreshState
): MobileRefreshPlan {
  if (state.inFlight) return 'skip';
  if (
    source === 'focus' &&
    state.lastFinishedAt !== null &&
    state.now - state.lastFinishedAt < FOCUS_FULL_SYNC_COOLDOWN_MS
  ) {
    return 'local';
  }
  return 'full';
}

/**
 * Remember when a full refresh last finished successfully enough to justify
 * skipping the server sync on a later focus event. A local refresh never
 * touches the server, and neither a failed nor a disabled full refresh proves
 * that the phone just synced, so only a full refresh whose endpoint state was
 * online advances the timestamp.
 */
export function nextMobileRefreshFinishedAt(
  previous: number | null,
  plan: MobileRefreshPlan,
  endpointState: string | null | undefined,
  now: number
): number | null {
  if (plan === 'full' && endpointState === 'online') return now;
  return previous;
}
