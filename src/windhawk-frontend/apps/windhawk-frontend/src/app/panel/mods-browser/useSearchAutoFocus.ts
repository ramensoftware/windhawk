import type { ContextMenuCheckItem } from '@app/nativeContextMenu';
import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import usePersistedFlag from '../shared/usePersistedFlag';

// Stored as the opt-out, so a fresh install focuses the box.
const NO_AUTO_FOCUS_STORAGE_KEY = 'modSearchNoAutoFocus';

/**
 * Whether the mod search box takes focus when its page opens, and the check box
 * its context menu offers to turn that off and on.
 */
export function useSearchAutoFocus() {
  const { t } = useTranslation();
  const [noAutoFocus, toggleNoAutoFocus] = usePersistedFlag(
    NO_AUTO_FOCUS_STORAGE_KEY
  );

  const contextMenuItems = useMemo<ContextMenuCheckItem[]>(
    () => [
      {
        key: 'autoFocus',
        label: t('modSearch.autoFocus'),
        checked: !noAutoFocus,
        onClick: toggleNoAutoFocus,
      },
    ],
    [t, noAutoFocus, toggleNoAutoFocus]
  );

  return { autoFocus: !noAutoFocus, contextMenuItems };
}
