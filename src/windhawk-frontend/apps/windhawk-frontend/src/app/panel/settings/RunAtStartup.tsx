import { isWireError } from '@app/feedback';
import { useNavigationBlock } from '@app/navigationBlock';
import { SettingRow, SettingRowMeta } from '@app/panel/shared/SettingRow';
import { useReadWriteGuard } from '@app/panel/shared/useReadWriteGuard';
import { useResync } from '@app/panel/shared/useResync';
import {
  surfaceUnreportedWireError,
  useGetRunAtStartup,
  useSetRunAtStartup,
} from '@app/webviewIPC';
import { App, Switch } from 'antd';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import styled from 'styled-components';

// A path reads left to right in any language, and an RTL paragraph would
// reorder its neutral runs - a trailing parenthesis, a separator. It sits where
// the dialog's own text does.
const ConflictPath = styled.p.attrs({ dir: 'ltr' })`
  unicode-bidi: isolate;
  text-align: match-parent;
  font-family: 'Consolas', 'Monaco', 'Courier New', monospace;
  overflow-wrap: anywhere;
`;

type RunAtStartupState = {
  available: boolean;
  enabled: boolean;
};

/**
 * The run-at-startup switch: a shortcut in the Windows Startup folder that
 * starts this copy in the tray. Drawn only where the host offers it, which is
 * a portable copy; on is a shortcut that starts this copy, so one that starts
 * another file reads as off, and turning the switch on asks before replacing
 * it.
 *
 * The shortcut is outside the app's own settings, so it is read on its own,
 * on mount and again when the window comes back.
 */
export function RunAtStartup() {
  const { t } = useTranslation();

  const [state, setState] = useState<RunAtStartupState | null>(null);

  const { getRunAtStartup } = useGetRunAtStartup();
  const { setRunAtStartup, setRunAtStartupPending } = useSetRunAtStartup();
  const { mark, write, overtaken } = useReadWriteGuard();

  // The failure the reads last told of, while they go on failing with it.
  const toldReadFailure = useRef<string | null>(null);

  const readState = useCallback(async () => {
    const at = mark();
    const result = await getRunAtStartup({});
    if (result.status !== 'reply' || overtaken(at)) {
      return;
    }
    // A read the host could not make says nothing new of a state already shown.
    const { available, enabled, error } = result.data;
    if (isWireError(error)) {
      const failure = `${error.code}
${error.message}`;
      if (toldReadFailure.current !== failure) {
        toldReadFailure.current = failure;
        surfaceUnreportedWireError(error);
      }
    } else {
      toldReadFailure.current = null;
    }
    setState((held) =>
      held && isWireError(error)
        ? held
        : { available: available === true, enabled: enabled === true }
    );
  }, [getRunAtStartup, mark, overtaken]);

  useResync(readState, { onMount: true });

  // The confirmation renders outside the route tree, so a route change would
  // leave it over another page, still able to write the shortcut; nor does it
  // unmount with the page.
  const { modal } = App.useApp();
  const [replaceConfirmOpen, setReplaceConfirmOpen] = useState(false);
  useNavigationBlock(replaceConfirmOpen);
  const replaceConfirm = useRef<ReturnType<typeof modal.confirm> | null>(null);
  useEffect(() => () => replaceConfirm.current?.destroy(), []);

  // The reply says what the shortcut is left as, a failed write included.
  const writeState = async (enabled: boolean, replace = false) => {
    const result = await write(() =>
      setRunAtStartup(replace ? { enabled, replace: true } : { enabled })
    );
    if (result.status !== 'reply') {
      return;
    }
    const reply = result.data;
    if (typeof reply.enabled === 'boolean') {
      setState((held) => held && { ...held, enabled: reply.enabled });
    }
    if (reply.conflictPath !== undefined) {
      confirmReplace(reply.conflictPath);
    }
  };

  const confirmReplace = (conflictPath: string) => {
    const close = () => {
      replaceConfirm.current = null;
      setReplaceConfirmOpen(false);
    };
    setReplaceConfirmOpen(true);
    replaceConfirm.current = modal.confirm({
      title: t('settings.runAtStartup.replaceTitle'),
      content: (
        <>
          <p>{t('settings.runAtStartup.replaceDescription')}</p>
          {conflictPath && (
            <ConflictPath data-testid="run-at-startup-conflict-path">
              {conflictPath}
            </ConflictPath>
          )}
          <p>{t('settings.runAtStartup.replaceQuestion')}</p>
        </>
      ),
      okText: t('settings.runAtStartup.replaceOk'),
      cancelText: t('general.actions.cancel'),
      onOk: () => {
        close();
        void writeState(true, true);
      },
      onCancel: close,
      closable: true,
      mask: { closable: true },
    });
  };

  if (!state?.available) {
    return null;
  }

  return (
    <SettingRow data-testid="app-setting" data-setting-key="runAtStartup">
      <SettingRowMeta
        title={t('settings.runAtStartup.title')}
        description={t('settings.runAtStartup.description')}
      />
      {/* One write at a time: the host carries out requests concurrently, so a
          second toggle could land before the first. */}
      <Switch
        data-testid="app-setting-switch"
        checked={state.enabled}
        loading={setRunAtStartupPending}
        onChange={(checked) => {
          void writeState(checked);
        }}
      />
    </SettingRow>
  );
}
