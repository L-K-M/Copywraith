export type AndroidBackAction =
  | 'close-share-result'
  | 'close-preview'
  | 'close-settings'
  | 'close-sync-details'
  | 'none';

export interface AndroidBackState {
  shareResultOpen?: boolean;
  previewOpen: boolean;
  settingsOpen: boolean;
  syncDetailsOpen: boolean;
}

/**
 * Pick the dialog the Android back button should close, topmost first.
 *
 * A back listener is only registered while one of these is open, so `none`
 * means there was nothing to dismiss.
 */
export function resolveBackAction(state: AndroidBackState): AndroidBackAction {
  if (state.shareResultOpen) return 'close-share-result';
  if (state.previewOpen) return 'close-preview';
  if (state.settingsOpen) return 'close-settings';
  if (state.syncDetailsOpen) return 'close-sync-details';
  return 'none';
}
