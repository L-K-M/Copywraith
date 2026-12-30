export type AndroidBackAction =
  | 'close-preview'
  | 'close-settings'
  | 'close-sync-details'
  | 'none';

export interface AndroidBackState {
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
  if (state.previewOpen) return 'close-preview';
  if (state.settingsOpen) return 'close-settings';
  if (state.syncDetailsOpen) return 'close-sync-details';
  return 'none';
}
