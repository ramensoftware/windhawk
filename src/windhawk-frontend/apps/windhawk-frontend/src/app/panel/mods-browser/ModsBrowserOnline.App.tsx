import { familyMemberOf } from '@app/utils';
import { editMod, forkMod, useGetRepositoryMods } from '@app/webviewIPC';
import { type GetRepositoryModsReplyData } from '@app/webviewIPCMessages';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { useParams } from 'react-router-dom';
import { useCacheRepositoryListing } from '../mod-details/useRepositoryModName';
import { useModGroups } from './groups';
import { useModOperation } from './modOperation';
import { ModsBrowserOnlineView } from './ModsBrowserOnline.View';
import { useCancelModOperation } from './useCancelModOperation';
import { type InstalledMods } from '../shared/installedMod';
import { useInstalledMods } from './useInstalledMods';

// A listed mod as the catalog describes it, taken from the reply type rather
// than restated: a field the host adds is one this screen already holds. Only
// the repository side - whether a mod is on the machine is the installed
// record's to answer, and that is the half the host goes on sending about.
type CatalogModDetails =
  NonNullable<GetRepositoryModsReplyData['mods']>[string]['repository'];

interface Props {
  ContentWrapper: React.ComponentType<
    React.ComponentPropsWithoutRef<'div'> & { $hidden?: boolean }
  >;
}

export function ModsBrowserOnlineApp({ ContentWrapper }: Props) {
  const { modId } = useParams<{ modId: string }>();

  const [initialDataPending, setInitialDataPending] = useState(true);
  const [catalogMods, setCatalogMods] = useState<Record<
    string,
    CatalogModDetails
  > | null>(null);
  const [externalCatalogError, setExternalCatalogError] = useState<
    string | undefined
  >(undefined);

  // The groups are the home screen's, but a family is grouped as one mod, so a
  // member installed here takes the place of the one it replaced.
  const { swapMembers: swapModGroupMembers } = useModGroups();

  const {
    installedMods,
    applyInstalledModsListing,
    rereadInstalledMods,
    modWriteMark,
    installMod,
    installModPending,
    compileMod,
    compileModPending,
    enableMod,
    deleteMod,
    updateModRating,
  } = useInstalledMods({ onModReplaced: swapModGroupMembers });

  // IPC: Fetch repository mods. The listing is a catalog with the machine
  // joined into it, and the two are taken apart here: the catalog stands as
  // fetched, while the machine's side goes on being answered about and is read
  // again, without the catalog, when the window comes back - so it is applied
  // at the mark this read was asked for.
  const { getRepositoryMods, getRepositoryModsPending } =
    useGetRepositoryMods();

  // The listing also names the mods a readme on this screen links to, and
  // flags the installed mods a details screen opens without one, so it is
  // handed to the cache those read rather than read again for them.
  const cacheRepositoryListing = useCacheRepositoryListing();

  const refreshRepositoryMods = useCallback(async () => {
    const at = modWriteMark();
    const result = await getRepositoryMods({});
    if (result.status !== 'reply') {
      return;
    }
    const catalog: Record<string, CatalogModDetails> = {};
    const installed: InstalledMods = {};
    for (const [listedModId, mod] of Object.entries(result.data.mods ?? {})) {
      catalog[listedModId] = mod.repository;
      if (mod.installed) {
        installed[listedModId] = mod.installed;
      }
    }
    setCatalogMods(result.data.mods && catalog);
    setExternalCatalogError(result.data.externalCatalogError);
    if (result.data.mods) {
      cacheRepositoryListing(
        result.data.mods,
        result.data.externalCatalogError
      );
    }
    applyInstalledModsListing(installed, at);
    setInitialDataPending(false);
  }, [
    getRepositoryMods,
    modWriteMark,
    applyInstalledModsListing,
    cacheRepositoryListing,
  ]);

  useEffect(() => {
    void (async () => {
      await refreshRepositoryMods();
    })();
  }, [refreshRepositoryMods]);

  // The listing joins in only the installed mods it lists, and the other member
  // of a mod's family is one it does not: the submission the catalog's entry
  // overrides, or the catalog mod it no longer lists. An install of the mod on
  // screen takes that one's place, so the machine's own listing is read for it.
  const installsDisplayedMod =
    !!modId && !!catalogMods?.[modId] && !installedMods?.[modId];
  useEffect(() => {
    if (installsDisplayedMod) {
      rereadInstalledMods();
    }
  }, [modId, installsDisplayedMod, rereadInstalledMods]);

  // What the progress modal is covering: named where the operation is posted,
  // since the reply to it goes to the caller that posted it and says nothing to
  // the modal or to the cancel button in it.
  const { operation: modOperation, track: trackModOperation } =
    useModOperation();

  // IPC: Cancel the install or compile the modal is covering
  const cancelModOperation = useCancelModOperation({
    installModPending,
    compileModPending,
    operation: modOperation,
  });

  // The catalog side of a listed mod. Held rather than written inline: the view
  // filters and sorts the whole catalog behind a memo over these, and an
  // accessor rebuilt each render is a memo that never holds.
  const getModMetadata = useCallback(
    (mod: CatalogModDetails) => mod.metadata,
    []
  );
  const getModMetadataEnglish = useCallback(
    (mod: CatalogModDetails) => mod.metadataEnglish,
    []
  );
  const getModDetails = useCallback((mod: CatalogModDetails) => mod.details, []);
  const getModSubmission = useCallback(
    (mod: CatalogModDetails) => ({
      revision: mod.source?.sha256,
      pullRequest: mod.pullRequest,
    }),
    []
  );

  // Build app props for ModDetails (only if modId is displayed)
  const modDetailsAppProps = useMemo(() => {
    if (!modId || !catalogMods?.[modId]) {
      return undefined;
    }

    // A mod whose family member is on the machine in its place is installed
    // over that one: one member of a family runs at a time.
    const familyMember = familyMemberOf(modId);
    const replacesModId =
      !installedMods?.[modId] && familyMember && installedMods?.[familyMember]
        ? familyMember
        : undefined;

    return {
      installedModDetails: installedMods?.[modId],
      loadRepositoryData: true,
      replacesModId,
      actions: {
        installMod: (modSource: string) => {
          trackModOperation(
            { modId },
            installMod(
              replacesModId
                ? { modId, modSource, replacesModId }
                : { modId, modSource }
            )
          );
        },
        updateMod: (modSource: string) => {
          trackModOperation(
            { modId, updating: true },
            installMod({ modId, modSource })
          );
        },
        forkModFromSource: (modSource: string) => forkMod({ modId, modSource }),
        compileMod: () => trackModOperation({ modId }, compileMod({ modId })),
        enableMod: (enable: boolean) => enableMod({ modId, enable }),
        editMod: () => editMod({ modId }),
        forkMod: () => forkMod({ modId }),
        deleteMod: () => deleteMod({ modId }),
        updateModRating: (newRating: number) => updateModRating({ modId, rating: newRating }),
      },
    };
  }, [modId, catalogMods, installedMods, installMod, compileMod, trackModOperation, enableMod, deleteMod, updateModRating]);

  // Waiting on a listing with none in hand: the fetch this screen opens with, and
  // equally the one the failure screen's retry sends. That retry is a round trip
  // over the network, and an error page left up for the whole of it is a press of
  // the button that cannot be told from no press at all; the page coming back
  // after the wait is what says the second attempt failed too.
  const waitingForListing =
    initialDataPending || (!catalogMods && getRepositoryModsPending);

  return (
    <ModsBrowserOnlineView
      ContentWrapper={ContentWrapper}
      repositoryMods={catalogMods}
      initialDataPending={waitingForListing}
      displayedModId={modId}
      getModMetadata={getModMetadata}
      getModMetadataEnglish={getModMetadataEnglish}
      getModDetails={getModDetails}
      getModSubmission={getModSubmission}
      externalCatalogError={externalCatalogError}
      installedMods={installedMods}
      showInstallationFilter={true} // Show installation filter in the app build
      installModPending={installModPending}
      compileModPending={compileModPending}
      modOperation={modOperation}
      onCancelModOperation={cancelModOperation}
      onRetry={refreshRepositoryMods}
      modDetailsAppProps={modDetailsAppProps}
    />
  );
}
