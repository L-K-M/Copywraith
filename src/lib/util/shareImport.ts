/** A shared file the Android plugin could not stage. */
export interface RejectedShare {
  file_name: string;
  reason: string;
}

export interface ShareImportResult {
  imported: number;
  skipped: number;
  rejected?: RejectedShare[];
}

export interface ShareImportSummary {
  title: string;
  message: string;
  detail: string;
  /** Success toast text, or null when nothing was imported. */
  notify: string | null;
  /** Keep the dialog open until the user presses OK. */
  keepOpen: boolean;
}

/** Why a shared file was skipped, as a sentence ending in a period. */
export function rejectedShareReason(reason: string): string {
  switch (reason) {
    case 'too_large':
      return 'is larger than 64 MB and was not imported.';
    case 'unreadable':
      return 'could not be read and was not imported.';
    default:
      return 'could not be imported.';
  }
}

/** One line per skipped file, with a neutral name when the sender gave none. */
export function describeRejectedShares(rejected: RejectedShare[]): string {
  return rejected
    .map((item) => {
      const name = item.file_name?.trim() || 'A shared file';
      return `${name} ${rejectedShareReason(item.reason)}`;
    })
    .join(' ');
}

/**
 * Decide what the share-import modal should say after an import.
 *
 * A share can bring items, skipped files, both, or a duplicate that was
 * already in history; each case gets its own wording so "No new shared items
 * were waiting" is not shown after a share that was actually skipped.
 */
export function summarizeShareImport(result: ShareImportResult): ShareImportSummary {
  const rejected = result.rejected ?? [];
  const itemLabel = `${result.imported} shared item${result.imported === 1 ? '' : 's'}`;

  if (result.imported > 0 && rejected.length === 0) {
    return {
      title: 'Share Import Complete',
      message: `Imported ${itemLabel}.`,
      detail: 'Shared items are now in local history.',
      notify: `Imported ${itemLabel}.`,
      keepOpen: false
    };
  }

  if (result.imported > 0) {
    return {
      title: 'Share Import Finished with Warnings',
      message: `Imported ${itemLabel}.`,
      detail: describeRejectedShares(rejected),
      notify: `Imported ${itemLabel}.`,
      keepOpen: true
    };
  }

  if (rejected.length > 0) {
    return {
      title: 'Shared Items Skipped',
      message:
        rejected.length === 1
          ? 'One shared file was not imported.'
          : `${rejected.length} shared files were not imported.`,
      detail: describeRejectedShares(rejected),
      notify: null,
      keepOpen: true
    };
  }

  if (result.skipped > 0) {
    return {
      title: 'Nothing New to Import',
      message: 'Shared items already in your history were kept once, not duplicated.',
      detail: '',
      notify: null,
      keepOpen: false
    };
  }

  return {
    title: 'No Shared Items Imported',
    message: 'No new shared items were waiting.',
    detail: '',
    notify: null,
    keepOpen: false
  };
}
