import EllipsisText from '@app/components/EllipsisText';
import { PopconfirmModal } from '@app/components/InputWithContextMenu';
import LinkifiedText from '@app/components/LinkifiedText';
import { SplitButton } from '@app/components/SplitButton';
import {
  getDisplayModId,
  isCatalogModId,
  isExternalModId,
  sanitizeUrl,
  testIdProps,
} from '@app/utils';
import { type ModMetadata, type RepositoryDetails, type UpdateSuppression } from '@app/webviewIPCMessages';
import { faGithubAlt, faXTwitter } from '@fortawesome/free-brands-svg-icons';
import {
  faArrowLeft,
  faArrowRight,
  faComment,
  faHeart,
  faHome,
  faUser,
} from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { Alert, Button, Card, ConfigProvider, Divider, Modal, Rate, Tag, Tooltip } from 'antd';
import React, { Fragment, useContext, useState } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import styled from 'styled-components';
import { DevModeAction, ModMetadataLine } from '../shared';
import { ExternalModIcon } from '../shared/ModKindIcon';
import NukedReason from '../shared/NukedReason';
import ModReviewsModal from '../shared/reviews/ModReviewsModal';
import type {
  HeaderActions,
  InstalledModAction,
  ModDetailsState,
} from './modDetailsState';
import ModPageButtons, { OpenInBrowserButton } from './ModPageButtons';
import UserConfigIcon from './UserConfigIcon';
import { useOpenInWindhawk } from './useOpenInWindhawk';

const WINDHAWK_SETUP_URL =
  'https://ramensoftware.com/downloads/windhawk_setup.exe';

const ModDetailsHeaderWrapper = styled.div`
  display: flex;
  margin-bottom: 4px;

  // https://stackoverflow.com/q/26465745
  .ant-card-meta {
    min-width: 0;
  }
`;

const BackButton = styled(Button)`
  flex-shrink: 0;
  margin-inline-end: 12px;
  // Center vertically with text:
  margin-top: -8px;
`;

const CardTitleWrapper = styled.div`
  padding-bottom: 4px;
`;

const CardTitleFirstLine = styled.div`
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  column-gap: 8px;

  > * {
    text-overflow: ellipsis;
    overflow: hidden;
  }

  > :not(:first-child) {
    font-size: 14px;
    font-weight: normal;
  }
`;

const CardTitleModId = styled.div`
  border-radius: var(--whui-radius-sm);
  background: var(--whui-chip-bg);
  padding: 1px 4px;
`;

// The line's column gap spaces it.
const FlaggedTag = styled(Tag)`
  margin: 0;
`;

const HeaderExternalIcon = styled(ExternalModIcon)`
  width: 20px;
  height: 20px;
`;

// The card's title line does not wrap, and an alert under it has to be read
// whole.
const HeaderAlert = styled(Alert)`
  margin-top: 8px;
  white-space: normal;
  font-weight: normal;
`;

const CardTitleDescription = styled(EllipsisText)`
  display: block !important;
  color: var(--whui-text-muted);
  font-size: 14px;
  font-weight: normal;
`;

const ModRate = styled(Rate)`
  line-height: 0.7;

  // Centered by its box, a star's lower points hang below the text's baseline
  // and it reads as sitting low; a pixel up centers it by eye.
  position: relative;
  top: -1px;
`;

// The stars and, past a divider, the way to the reviews.
const RatingLine = styled.div`
  display: flex;
  align-items: center;
  // As much space over the stars as under them, down to the buttons.
  margin-top: 4px;
`;

// Centered between the last star and the icon: the button's own border and
// padding lie between it and the icon, so the star's side gets as much.
const RatingDivider = styled(Divider)`
  margin-inline-start: 16px;
`;

const ReviewsButton = styled(Button)`
  color: var(--whui-text-secondary);
`;

const HeartIcon = styled(FontAwesomeIcon)`
  color: #ff4d4f;
`;

// The heart sits closer to its label than antd's icon gap. Doubled to outrank
// antd's .ant-btn.
const DonateButton = styled(Button)`
  && {
    gap: 4px;
  }
`;

// In the button's text color: the icon's own primary color is the background of
// the primary button it sits on.
const ButtonUserConfigIcon = styled(UserConfigIcon)`
  color: inherit;
`;

const CardTitleButtons = styled.div`
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 8px;

  // A row with nothing in it is a gap under the description: a preview offers no
  // actions, and a mod with nothing to donate to leaves it empty there.
  &:empty {
    display: none;
  }
`;

// The zeroed font size drops the baseline gap an inline button leaves under
// itself, which would otherwise misalign it against its neighbors in the row.
const CardTitleButtonWrapper = styled.div`
  font-size: 0;
`;

// A line of its own under the buttons, in the row that holds them.
const NotInstalledNotice = styled.div`
  flex-basis: 100%;
  color: var(--whui-text-muted);
  font-size: 14px;
  font-weight: normal;
`;

const ModInstallationAlert = styled(Alert)`
  line-height: 1.2;
`;

const ModInstallationModalContent = styled.div`
  display: flex;
  flex-direction: column;
  row-gap: 24px;
`;

const ModInstallationDetails = styled.div`
  display: grid;
  grid-template-columns: 20px auto;
  align-items: center;
  row-gap: 4px;
`;

const ModInstallationDetailsVerified = styled.span`
  text-decoration: underline dotted;
  cursor: help;
`;

function VerifiedLabel() {
  const { t } = useTranslation();

  return (
    <Tooltip
      title={
        <Trans
          t={t}
          i18nKey="installModal.verifiedTooltip"
          components={[<strong />]}
        />
      }
      placement="bottom"
    >
      <ModInstallationDetailsVerified>
        {t('installModal.verified')}
      </ModInstallationDetailsVerified>
    </Tooltip>
  );
}

// `external`: the mod waits for review, and its X (Twitter) profile is left out
// as if it named none - nobody checked that account, and the row would label it
// verified. The GitHub profile is the submission's author, which the catalog's
// automation checks.
function ModInstallationDetailsGrid(props: {
  modMetadata: ModMetadata;
  external: boolean;
}) {
  const { t } = useTranslation();

  const { modMetadata, external } = props;

  return (
    <ModInstallationDetails>
      {modMetadata.author && (
        <>
          <FontAwesomeIcon icon={faUser} />
          <div>
            <strong>{t('general.modAuthor.title')}:</strong> {modMetadata.author}
          </div>
        </>
      )}
      {modMetadata.homepage && (
        <>
          <FontAwesomeIcon icon={faHome} />
          <div>
            <strong>{t('general.modAuthor.homepage')}:</strong>{' '}
            <a href={sanitizeUrl(modMetadata.homepage)}>{modMetadata.homepage}</a>
          </div>
        </>
      )}
      {modMetadata.github && (
        <>
          <FontAwesomeIcon icon={faGithubAlt} />
          <div>
            <strong>
              {t('general.modAuthor.github')} (<VerifiedLabel />
              ):
            </strong>{' '}
            <a href={sanitizeUrl(modMetadata.github)}>
              {modMetadata.github.replace(
                /^https:\/\/github\.com\/([a-z0-9-]+)$/i,
                '$1'
              )}
            </a>
          </div>
        </>
      )}
      {modMetadata.twitter && !external && (
        <>
          <FontAwesomeIcon icon={faXTwitter} />
          <div>
            <strong>
              {t('general.modAuthor.twitter')} (<VerifiedLabel />
              ):
            </strong>{' '}
            <a href={sanitizeUrl(modMetadata.twitter)}>
              {modMetadata.twitter.replace(
                /^https:\/\/(?:twitter|x)\.com\/([a-z0-9_]+)$/i,
                '@$1'
              )}
            </a>
          </div>
        </>
      )}
    </ModInstallationDetails>
  );
}

// A control the catalog blocks, giving its reason on hover. Without a reason the
// control is drawn as it is.
function WithNukedReason(props: {
  reason: string | null | undefined;
  children: React.ReactElement;
}) {
  return props.reason ? (
    <Tooltip title={<NukedReason reason={props.reason} />} placement="bottom">
      {props.children}
    </Tooltip>
  ) : (
    props.children
  );
}

// The risk an install carries, weighed against who wrote the mod, before the
// source goes anywhere near the machine. An external mod's is told apart: nobody
// has reviewed it, and the warning links to its pull request where there is one.
// `note` says what the install takes the place of.
function InstallConfirmModal(props: {
  open: boolean;
  title: string;
  okText: string;
  okDisabled: boolean;
  note?: string;
  external: boolean;
  pullRequest?: string;
  modMetadata: ModMetadata;
  testId: string;
  onOk: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();

  return (
    <Modal
      title={props.title}
      open={props.open}
      centered={true}
      onOk={props.onOk}
      onCancel={props.onCancel}
      okText={props.okText}
      okButtonProps={{
        disabled: props.okDisabled,
        ...testIdProps(`${props.testId}-confirm`),
      }}
      cancelText={t('general.actions.cancel')}
    >
      <ModInstallationModalContent data-testid={props.testId}>
        {props.note && <div>{props.note}</div>}
        {props.external && (
          <ModInstallationAlert
            data-testid="install-modal-external-warning"
            title={<h3>{t('installModal.externalWarningTitle')}</h3>}
            description={
              <>
                {t('installModal.externalWarningDescription')}
                {props.pullRequest && (
                  <>
                    {' '}
                    <Trans
                      t={t}
                      i18nKey="installModal.externalViewSubmission"
                      components={[<a href={props.pullRequest}>submission</a>]}
                    />
                  </>
                )}
              </>
            }
            type="error"
            showIcon
          />
        )}
        <ModInstallationAlert
          title={<h3>{t('installModal.warningTitle')}</h3>}
          description={t('installModal.warningDescription')}
          type="warning"
          showIcon
        />
        <ModInstallationDetailsGrid
          modMetadata={props.modMetadata}
          external={props.external}
        />
      </ModInstallationModalContent>
    </Modal>
  );
}

// The writes the header's own buttons make. Which of them a click can reach is
// the resolver's answer, which reads the same state these were built from, so
// each is called straight rather than asked whether it is there.
export type HeaderCallbacks = {
  installMod: () => void;
  updateMod: () => void;
  // The suppression to store, as the union rather than its stored spelling:
  // the grammar has one implementation, in the contract package.
  disableUpdates: (suppression: UpdateSuppression) => void;
  allowUpdates: () => void;
  forkModFromSource: () => void;
  compileMod: () => void;
  enableMod: (enable: boolean) => void;
  editMod: () => void;
  forkMod: () => void;
  deleteMod: () => void;
  updateModRating: (newRating: number) => void;
};

// The actions the header draws and the writes behind them. One value because
// they answer together: a screen that wires no callbacks resolves no actions,
// and an action with nothing behind it is a button that would sit there forever.
export type HeaderActionsAndCallbacks = {
  actions: HeaderActions;
  callbacks: HeaderCallbacks;
};

// App-only header props
export type ModDetailsHeaderAppProps = {
  // Null where the screen's owner wired none of it. The editor's preview is such
  // a screen: every action it could show would report itself unavailable, and
  // the row of them is space that buys nothing. It says nothing about the tabs,
  // which reach the host on their own.
  headerActions: HeaderActionsAndCallbacks | null;
  // What the source an action would put on the machine says of the mod, which
  // the action's confirmation shows.
  actionMetadata: ModMetadata;
};

/**
 * The row of actions the app leads with, which the website build has none
 * of.
 *
 * Which actions the mod's state calls for was worked out by the resolver, so
 * every one of them is read off `actions` rather than decided again; what is
 * left here is which control each takes. Drawn only where the callbacks are
 * wired, which is what lets it read them straight rather than asking each one
 * whether it is there.
 */
function ModDetailsHeaderActions(props: {
  actions: HeaderActions;
  callbacks: HeaderCallbacks;
  // The install this confirms names the mod it is putting on the machine, and
  // shows what the source it puts there says of it.
  modName: string;
  modMetadata: ModMetadata;
  // Whether the mod waits for review, which the install confirmation warns of,
  // and the pull request it was submitted in, sanitized.
  external: boolean;
  pullRequest: string | undefined;
  // Whether the configuration shown, the enabled state included, is the
  // current user's own.
  userConfig: boolean;
  // The reason the catalog entry flags the version an install or update here
  // would bring for, which is what one it blocks reports.
  flagged: string | null;
}) {
  const { t } = useTranslation();

  const {
    actions,
    callbacks,
    modName,
    modMetadata,
    external,
    pullRequest,
    userConfig,
    flagged,
  } = props;
  const {
    offer: offerAction,
    mod: modAction,
    forkFromSource,
    installed: installedActions,
    nuked,
  } = actions;

  // The reason each action the catalog blocks gives: the flag on the catalog
  // entry for what would put a version on the machine, and the one stored with
  // the copy on the machine for turning it on.
  const offerBlockedFor =
    offerAction?.kind === 'update' && offerAction.blockedBy === 'nuked'
      ? flagged
      : null;
  const modBlockedFor =
    modAction?.kind === 'install' && modAction.blockedBy === 'nuked'
      ? flagged
      : modAction?.kind === 'enable' && modAction.blockedBy === 'nuked'
        ? nuked?.reason
        : null;

  const [isInstallModalOpen, setIsInstallModalOpen] = useState(false);
  const [isSwitchModalOpen, setIsSwitchModalOpen] = useState(false);

  // An external mod's catalog offer installs another mod in its place, which is
  // confirmed first.
  const switchesToCatalog =
    offerAction?.kind === 'update' && offerAction.external === 'catalog';

  // The control each action on the copy on the machine takes. Keyed by the
  // action so the row is drawn in the order the resolver listed them, and so
  // that adding one to that list is a compile error until there is a control for
  // it.
  const installedActionControls: Record<InstalledModAction, React.ReactNode> = {
    edit: (
      <DevModeAction
        popconfirmPlacement="bottom"
        onClick={() => callbacks.editMod()}
        renderButton={({ onClick, loading }) => (
          <Button type="primary" size="small" onClick={onClick} loading={loading}>
            {t('mod.edit')}
          </Button>
        )}
      />
    ),
    fork: (
      <DevModeAction
        popconfirmPlacement="bottom"
        onClick={() => callbacks.forkMod()}
        renderButton={({ onClick, loading }) => (
          <Button type="primary" size="small" onClick={onClick} loading={loading}>
            {t('mod.fork')}
          </Button>
        )}
      />
    ),
    remove: (
      <PopconfirmModal
        placement="bottom"
        title={t('mod.removeConfirm')}
        okText={t('mod.removeConfirmOk')}
        cancelText={t('general.actions.cancel')}
        okButtonProps={{ danger: true }}
        onConfirm={() => callbacks.deleteMod()}
      >
        <Button type="primary" size="small" data-testid="mod-action-remove">
          {t('mod.remove')}
        </Button>
      </PopconfirmModal>
    ),
  };

  // The move names itself after the direction it goes in, or after the mod it
  // puts in this one's place.
  const updateLabel = switchesToCatalog
    ? t('modDetails.external.switchToCatalog')
    : offerAction?.kind === 'update' && offerAction.downgrade
      ? t('mod.downgrade')
      : t('general.actions.update');

  const onUpdate = switchesToCatalog
    ? () => setIsSwitchModalOpen(true)
    : callbacks.updateMod;

  // What the update action offers besides itself, in the order the menu under it
  // reads: the version the offer brings, and every version. An external mod's
  // offer is of a revision, which no version pin can name - nor can an empty
  // label, which an external revision can carry.
  const refusableVersion =
    offerAction?.kind === 'update' ? offerAction.refusableVersion : null;
  const refusalMenuItems = refusableVersion !== null
    ? [
        ...((offerAction?.kind === 'update' && offerAction.external) ||
        !refusableVersion
          ? []
          : [
              {
                key: 'disable-for-version',
                label: t('modDetails.updates.disableForVersion', {
                  version: refusableVersion,
                }),
                onClick: () =>
                  callbacks.disableUpdates({
                    kind: 'pinned',
                    version: refusableVersion,
                  }),
              },
            ]),
        {
          key: 'disable-all',
          label: t('modDetails.updates.disableAll'),
          onClick: () => callbacks.disableUpdates({ kind: 'all' }),
        },
      ]
    : [];

  // An install over the other member of the mod's family names it: the
  // catalog's copy for an external mod, and the reverse.
  const replacesFamilyMember =
    modAction?.kind === 'install' && modAction.replacesFamilyMember;

  return (
    <>
      {offerAction?.kind === 'allow-updates' && (
        <Button
          type="primary"
          size="small"
          data-testid="mod-action-allow-updates"
          onClick={() => callbacks.allowUpdates()}
        >
          {t('modDetails.updates.allow')}
        </Button>
      )}
      {offerAction?.kind === 'update' && (
        <WithNukedReason reason={offerBlockedFor}>
          <CardTitleButtonWrapper data-testid="mod-action-update">
            {refusalMenuItems.length > 0 ? (
              <SplitButton
                type="primary"
                size="small"
                disabled={!!offerAction.blockedBy}
                onClick={onUpdate}
                menu={{ items: refusalMenuItems }}
              >
                {updateLabel}
              </SplitButton>
            ) : (
              <Button
                type="primary"
                size="small"
                disabled={!!offerAction.blockedBy}
                onClick={onUpdate}
              >
                {updateLabel}
              </Button>
            )}
          </CardTitleButtonWrapper>
        </WithNukedReason>
      )}
      {switchesToCatalog && (
        <InstallConfirmModal
          open={isSwitchModalOpen}
          title={t('modDetails.external.switchTitle', { mod: modName })}
          okText={t('modDetails.external.switchOk')}
          okDisabled={!!offerAction?.blockedBy}
          note={t('modDetails.external.switchNote')}
          external={false}
          modMetadata={modMetadata}
          testId="switch-modal"
          onOk={() => {
            callbacks.updateMod();
            setIsSwitchModalOpen(false);
          }}
          onCancel={() => setIsSwitchModalOpen(false)}
        />
      )}
      {modAction?.kind === 'install' && (
        <>
          <WithNukedReason reason={modBlockedFor}>
            <Button
              type="primary"
              size="small"
              data-testid="mod-action-install"
              disabled={!!modAction.blockedBy}
              onClick={() => setIsInstallModalOpen(true)}
            >
              {!replacesFamilyMember
                ? t('mod.install')
                : external
                  ? t('modDetails.external.replaceCatalog')
                  : t('modDetails.external.replaceExternal')}
            </Button>
          </WithNukedReason>
          <InstallConfirmModal
            open={isInstallModalOpen}
            title={t('installModal.title', { mod: modName })}
            okText={
              external
                ? t('installModal.externalAcceptButton')
                : t('installModal.acceptButton')
            }
            okDisabled={!!modAction.blockedBy}
            note={
              !replacesFamilyMember
                ? undefined
                : external
                  ? t('modDetails.external.replaceCatalogNote')
                  : t('modDetails.external.replaceExternalNote')
            }
            external={external}
            pullRequest={pullRequest}
            modMetadata={modMetadata}
            testId="install-modal"
            onOk={() => {
              callbacks.installMod();
              setIsInstallModalOpen(false);
            }}
            onCancel={() => setIsInstallModalOpen(false)}
          />
        </>
      )}
      {modAction?.kind === 'compile' && (
        <Button
          type="primary"
          size="small"
          data-testid="mod-action-compile"
          onClick={() => callbacks.compileMod()}
        >
          {t('mod.compile')}
        </Button>
      )}
      {modAction?.kind === 'enable' && (
        <WithNukedReason reason={modBlockedFor}>
          <Button
            type="primary"
            size="small"
            data-testid={
              modAction.enable ? 'mod-action-enable' : 'mod-action-disable'
            }
            disabled={!!modAction.blockedBy}
            onClick={() => callbacks.enableMod(modAction.enable)}
          >
            {modAction.enable ? t('mod.enable') : t('mod.disable')}
            {userConfig && <ButtonUserConfigIcon />}
          </Button>
        </WithNukedReason>
      )}
      {installedActions.map((installedAction) => (
        <Fragment key={installedAction}>
          {installedActionControls[installedAction]}
        </Fragment>
      ))}
      {forkFromSource && (
        <DevModeAction
          disabled={!!forkFromSource.blockedBy}
          popconfirmPlacement="bottom"
          onClick={() => callbacks.forkModFromSource()}
          renderButton={({ onClick, loading }) => (
            <Button
              type="primary"
              size="small"
              disabled={!!forkFromSource.blockedBy}
              onClick={onClick}
              loading={loading}
            >
              {t('mod.fork')}
            </Button>
          )}
        />
      )}
    </>
  );
}

/**
 * What the website leads with in place of the actions: the app to get, and, for
 * a visitor who can have it (Windows is the one pre-click gate), the link that
 * opens the mod in it. The launch is watched rather than known, and a click
 * that observably went nowhere says so under the buttons, with the download a
 * click away; a launch, or the browser's own prompt about one, says nothing.
 */
function ModDetailsWebsiteActions(props: { modId: string }) {
  const { t } = useTranslation();

  const { modId } = props;

  const { href, open, pending, notInstalled } = useOpenInWindhawk(modId);

  // const shouldOfferOpenInWindhawk = isWindowsPlatform();
  const shouldOfferOpenInWindhawk = false; // TODO: Re-enable when Windhawk 2.0 is widely available

  return (
    <>
      <Button type="primary" size="small" href={WINDHAWK_SETUP_URL}>
        {t('website.modDetails.getWindhawk')}
      </Button>
      {shouldOfferOpenInWindhawk && (
        <Button
          type="primary"
          size="small"
          href={href}
          loading={pending}
          data-testid="mod-details-open-in-windhawk"
          onClick={open}
        >
          {t('website.modDetails.openInWindhawk')}
        </Button>
      )}
      {notInstalled && (
        <NotInstalledNotice role="status" data-testid="mod-details-not-installed">
          <Trans
            t={t}
            i18nKey="website.modDetails.notInstalled"
            components={[<a href={WINDHAWK_SETUP_URL}>Get Windhawk</a>]}
          />
        </NotInstalledNotice>
      )}
    </>
  );
}

// Where an external mod was submitted, and, for one on the machine, whether the
// external catalog no longer lists it.
export type ExternalModNotice = {
  pullRequest?: string;
  unlisted: boolean;
};

interface Props {
  topNode?: React.ReactNode;
  modId: string;
  modMetadata: ModMetadata;
  // The mod as it sits on the machine, and which of its versions is on screen.
  // The website build has no machine, and its owner says so once.
  state: ModDetailsState;
  repositoryDetails?: RepositoryDetails;
  // The reason the catalog entry flags the version an install or update here
  // would bring for.
  flagged?: string | null;
  external?: ExternalModNotice;
  // Absent where the screen is the whole of what its owner shows, leaving
  // nowhere for the way back to lead.
  goBack?: () => void;

  // App-specific props (all grouped together)
  appHeaderProps?: ModDetailsHeaderAppProps;
}

function ModDetailsHeader(props: Props) {
  const { t } = useTranslation();

  const { modId, modMetadata, state, repositoryDetails, goBack, appHeaderProps } = props;
  const flagged = props.flagged ?? null;

  // What this screen can do with the mod, and what to run for each. Null for a
  // screen that wires none of it - the rating goes with the rest, being one of
  // the writes a preview leaves out.
  const headerActions = appHeaderProps?.headerActions ?? null;
  const nuked = headerActions?.actions.nuked ?? null;

  // The mod's own copy on the machine, which the rating is a value of. Whether
  // it can be rated at all is the resolver's answer above.
  const { installed: installedMod, shown } = state;

  // The config the mod runs with, which describes that copy: a version being
  // read beside it runs with nothing. Absent for a mod never compiled.
  const modConfig =
    (shown.kind === 'installed' && installedMod?.config) || undefined;

  const { direction } = useContext(ConfigProvider.ConfigContext);

  const [reviewsOpen, setReviewsOpen] = useState(false);

  const displayModId = getDisplayModId(modId);

  const displayModName = modMetadata.name || displayModId;

  const isExternal = isExternalModId(modId);
  const pullRequestUrl = sanitizeUrl(props.external?.pullRequest);

  return (
    <ModDetailsHeaderWrapper>
      {goBack && (
        <BackButton
          type="text"
          icon={<FontAwesomeIcon icon={direction === 'rtl' ? faArrowRight : faArrowLeft} />}
          data-testid="mod-details-back"
          onClick={goBack}
        />
      )}
      <Card.Meta
        title={
          <>
            {props.topNode}
            <CardTitleWrapper>
              <CardTitleFirstLine>
                <div>{displayModName}</div>
                <Tooltip
                  title={t('modDetails.header.modId')}
                  placement="bottom"
                >
                  <CardTitleModId>{displayModId}</CardTitleModId>
                </Tooltip>
                {isExternal && (
                  <Tooltip title={t('mod.external')} placement="bottom">
                    <HeaderExternalIcon
                      data-testid="mod-details-external-icon"
                      aria-label={t('mod.external')}
                    />
                  </Tooltip>
                )}
                {flagged && (
                  <WithNukedReason reason={flagged}>
                    <FlaggedTag color="error" data-testid="mod-details-flagged">
                      {t('mod.nuked.badge')}
                    </FlaggedTag>
                  </WithNukedReason>
                )}
                {/* Only a catalog mod has a page. The website is the page, and
                    offers it nowhere else. An external mod's pull request is
                    opened in its stead. */}
                {isCatalogModId(modId) ? (
                  <ModPageButtons
                    modId={modId}
                    modName={displayModName}
                    openInBrowser={!!appHeaderProps}
                  />
                ) : (
                  pullRequestUrl && (
                    <OpenInBrowserButton
                      url={pullRequestUrl}
                      label={t('modDetails.external.viewSubmission')}
                    />
                  )
                )}
              </CardTitleFirstLine>
              <ModMetadataLine
                modMetadata={modMetadata}
                customProcesses={modConfig && {
                  include: modConfig.includeCustom,
                  exclude: modConfig.excludeCustom,
                  includeExcludeCustomOnly: modConfig.includeExcludeCustomOnly,
                  patternsMatchCriticalSystemProcesses: modConfig.patternsMatchCriticalSystemProcesses,
                }}
                repositoryDetails={repositoryDetails}
              />
              {modMetadata.description && (
                <CardTitleDescription tooltipPlacement="bottom">
                  {modMetadata.description}
                </CardTitleDescription>
              )}
              {isExternal && props.external?.unlisted && (
                <HeaderAlert
                  type="warning"
                  showIcon
                  data-testid="mod-details-external-unlisted"
                  title={t('modDetails.external.unlisted')}
                />
              )}
              {nuked && (
                <HeaderAlert
                  type="error"
                  showIcon
                  data-testid="mod-details-nuked"
                  title={t('mod.nuked.title')}
                  description={
                    <>
                      <div>
                        <LinkifiedText text={nuked.reason} />
                      </div>
                      <div>
                        {nuked.restoredByUpdate
                          ? t('mod.nuked.restoredByUpdate')
                          : t('mod.nuked.staysDisabled')}
                      </div>
                    </>
                  }
                />
              )}
              {headerActions &&
                (headerActions.actions.rate || headerActions.actions.review) && (
                  <RatingLine>
                    {headerActions.actions.rate && (
                      <ModRate
                        value={installedMod?.userRating}
                        onChange={(newRating) =>
                          headerActions.callbacks.updateModRating(newRating)
                        }
                      />
                    )}
                    {headerActions.actions.rate && headerActions.actions.review && (
                      <RatingDivider orientation="vertical" />
                    )}
                    {headerActions.actions.review && (
                      <ReviewsButton
                        type="text"
                        size="small"
                        data-testid="mod-details-reviews"
                        onClick={() => setReviewsOpen(true)}
                      >
                        <FontAwesomeIcon icon={faComment} />
                        {t('mod.reviews.label')}
                      </ReviewsButton>
                    )}
                  </RatingLine>
                )}
              {reviewsOpen && (
                <ModReviewsModal
                  modId={modId}
                  modName={displayModName}
                  posting={{ modVersion: installedMod?.metadata?.version }}
                  onClose={() => setReviewsOpen(false)}
                />
              )}
              <CardTitleButtons data-testid="mod-actions">
                {!appHeaderProps ? (
                  <ModDetailsWebsiteActions modId={modId} />
                ) : headerActions && (
                  <ModDetailsHeaderActions
                    actions={headerActions.actions}
                    callbacks={headerActions.callbacks}
                    modName={displayModName}
                    modMetadata={appHeaderProps.actionMetadata}
                    external={isExternal}
                    pullRequest={pullRequestUrl}
                    userConfig={installedMod?.config?.userScope === 'active'}
                    flagged={flagged}
                  />
                )}
                {/* Not an action on the mod but a link away from it, which
                    stands whether or not this screen can act. */}
                {appHeaderProps && modMetadata.donateUrl && (
                  <DonateButton
                    type="primary"
                    size="small"
                    href={sanitizeUrl(modMetadata.donateUrl)}
                    target="_blank"
                  >
                    <HeartIcon icon={faHeart} />
                    {t('mod.donate')}
                  </DonateButton>
                )}
              </CardTitleButtons>
            </CardTitleWrapper>
          </>
        }
      />
    </ModDetailsHeaderWrapper>
  );
}

export default ModDetailsHeader;
