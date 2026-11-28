import { useNavigationBlock } from '@app/navigationBlock';
import { SettingRow, SettingRowMeta } from '@app/panel/shared/SettingRow';
import { testIdProps } from '@app/utils';
import { App, Switch } from 'antd';
import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';

interface Props {
  checked: boolean;
  onChange: (checked: boolean) => void;
}

/**
 * The external mods switch: mods submitted to Windhawk that wait for review,
 * listed beside the catalog's and installable. Turning it on asks first, saying
 * what it risks; turning it off writes at once.
 */
export function ShowExternalMods({ checked, onChange }: Props) {
  const { t } = useTranslation();

  // The confirmation renders outside the route tree, so a route change would
  // leave it over another page, still able to turn the option on; nor does it
  // unmount with the page.
  const { modal } = App.useApp();
  const [confirmOpen, setConfirmOpen] = useState(false);
  useNavigationBlock(confirmOpen);
  const confirm = useRef<ReturnType<typeof modal.confirm> | null>(null);
  useEffect(() => () => confirm.current?.destroy(), []);

  const confirmTurningOn = () => {
    const close = () => {
      confirm.current = null;
      setConfirmOpen(false);
    };
    setConfirmOpen(true);
    confirm.current = modal.confirm({
      title: t('settings.showExternalMods.warningTitle'),
      width: 480,
      content: (
        <div data-testid="show-external-mods-warning">
          <p>{t('settings.showExternalMods.warningNotReviewed')}</p>
          <p>{t('settings.showExternalMods.warningRisk')}</p>
          <p>{t('settings.showExternalMods.warningResponsibility')}</p>
        </div>
      ),
      okText: t('settings.showExternalMods.warningOk'),
      okButtonProps: testIdProps('show-external-mods-confirm'),
      cancelText: t('general.actions.cancel'),
      onOk: () => {
        close();
        onChange(true);
      },
      onCancel: close,
      closable: true,
      mask: { closable: true },
    });
  };

  return (
    <SettingRow data-testid="app-setting" data-setting-key="showExternalMods">
      <SettingRowMeta
        title={t('settings.showExternalMods.title')}
        description={t('settings.showExternalMods.description')}
      />
      <Switch
        data-testid="app-setting-switch"
        checked={checked}
        onChange={(next) => {
          if (next) {
            confirmTurningOn();
          } else {
            onChange(false);
          }
        }}
      />
    </SettingRow>
  );
}
