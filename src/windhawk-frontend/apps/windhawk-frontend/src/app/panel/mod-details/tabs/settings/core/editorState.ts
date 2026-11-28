/**
 * Pure state model for the mod settings editor.
 *
 * The editor works over a flat settings map (`ModSettings`, dotted/bracketed
 * keys) in one of two modes: a form ("ui") or a YAML text buffer. This module
 * owns the single source of truth for that editing state as a reducer, plus the
 * pure helpers that derive dirtiness and rewrite array-index keys.
 *
 * It holds no React, i18n, storage, YAML, or IPC. Anything that needs those
 * (parsing YAML, reading saved text, talking to the backend) is done by the
 * hook, which then dispatches the plain actions below. `resolveInitialYaml`
 * takes those side-effecting pieces as injected dependencies so it stays pure
 * and testable.
 */

import { isKeyUnder, type ModSettings } from './yamlConverter';

// ============================================================================
// State and actions
// ============================================================================

export type UiWorking = {
  mode: 'ui';
  draft: ModSettings;
  // Prefixes for which the user added an array row that has no materialized
  // keys yet (an empty row). Maps a prefix to its highest requested index.
  arrayMaxIndex: Record<string, number>;
};

export type YamlWorking = {
  mode: 'yaml';
  text: string;
  // The text the buffer was seeded with, kept so hand-editing can be told by
  // comparison rather than by a flag a keystroke latches for good.
  seedText: string;
  // The ui draft captured when entering YAML mode, restored verbatim if the
  // user leaves without editing (regenerating from text would drop keys that
  // toYaml trims, e.g. values cleared to '' or 0).
  sourceDraft: ModSettings;
};

export type Working = UiWorking | YamlWorking;

export type EditorState =
  | { status: 'loading' }
  | { status: 'ready'; saved: ModSettings; working: Working };

export type EditorAction =
  | { type: 'loaded'; saved: ModSettings; working: Working }
  // The settings read again under an editor already loaded. `toYaml` renders a
  // YAML buffer rebuilt over the read, null where the settings have none, which
  // leaves the editor the form.
  | {
      type: 'refreshed';
      settings: ModSettings;
      canonical: SettingsCanonicalizer;
      toYaml: (settings: ModSettings) => string | null;
    }
  | { type: 'changeSetting'; key: string; value: string | number }
  | { type: 'addArrayItem'; prefix: string; index: number }
  | { type: 'removeArrayItem'; prefix: string; index: number }
  | { type: 'removeAllArrayItems'; prefix: string }
  | { type: 'moveArrayItem'; prefix: string; from: number; to: number }
  | { type: 'resetSetting'; keyPrefix: string; defaults: ModSettings }
  | { type: 'enterYamlMode'; text: string }
  | { type: 'setYamlText'; text: string }
  | { type: 'exitYamlMode'; draft: ModSettings }
  | { type: 'saveSucceeded'; savedSettings: ModSettings; savedText?: string };

export const initialEditorState: EditorState = { status: 'loading' };

export function makeUiWorking(draft: ModSettings): UiWorking {
  return { mode: 'ui', draft, arrayMaxIndex: {} };
}

export function makeYamlWorking(text: string, sourceDraft: ModSettings): YamlWorking {
  return { mode: 'yaml', text, seedText: text, sourceDraft };
}

/**
 * Whether the buffer was hand-edited, i.e. holds text other than the one it was
 * seeded with - so an edit typed back leaves nothing of it. The comparison is of
 * the raw text, not of the settings it parses to, because the text itself is
 * saved (yamlStorage keeps it to restore the user's comments and line breaks):
 * a difference in spacing alone is still something a save would persist.
 */
export function isYamlEdited(working: YamlWorking): boolean {
  return working.text !== working.seedText;
}

// ============================================================================
// Array-key helpers
// ============================================================================

/**
 * The highest array index the keys present in `settings` materialize under each
 * prefix, by prefix (e.g. `foo[2].bar` contributes index 2 for prefix `foo`). A
 * prefix no key holds an element under is absent.
 */
export function materializedMaxIndices(settings: ModSettings): Map<string, number> {
  const maxIndices = new Map<string, number>();
  for (const key of Object.keys(settings)) {
    for (let open = key.indexOf('['); open !== -1; open = key.indexOf('[', open + 1)) {
      const match = key.slice(open + 1).match(/^(\d+)\]/);
      if (match) {
        const prefix = key.slice(0, open);
        const index = parseInt(match[1], 10);
        if (index > (maxIndices.get(prefix) ?? -1)) {
          maxIndices.set(prefix, index);
        }
      }
    }
  }
  return maxIndices;
}

/**
 * The array index a key occupies directly under `prefix` (e.g. `foo[1].bar`
 * under `foo` is index 1), or null if the key is not an element of that array.
 */
export function indexAtPrefix(key: string, prefix: string): number | null {
  const open = prefix + '[';
  if (key.startsWith(open)) {
    const match = key.slice(open.length).match(/^(\d+)\]/);
    if (match) {
      return parseInt(match[1], 10);
    }
  }
  return null;
}

/**
 * Decrements the array index of a key under `prefix` when it sits after a
 * removed `index`, so surviving elements close the gap (`foo[2]` -> `foo[1]`
 * when index 1 is removed). Keys outside the array, or at/before the removed
 * index, are returned unchanged.
 */
export function rewriteKeyAfterRemove(key: string, prefix: string, index: number): string {
  const open = prefix + '[';
  if (key.startsWith(open)) {
    const match = key.slice(open.length).match(/^(\d+)(\].*$)/);
    if (match) {
      const keyIndex = parseInt(match[1], 10);
      if (keyIndex > index) {
        return prefix + '[' + (keyIndex - 1).toString() + match[2];
      }
    }
  }
  return key;
}

/**
 * Where an array index lands when the element at `from` is moved to `to`: the
 * moved element takes the target index, and the elements the move steps over
 * shift one place the other way to fill the place it left and open the place it
 * takes. An index outside the range the move spans stays where it is.
 */
function indexAfterMove(index: number, from: number, to: number): number {
  if (index === from) {
    return to;
  }
  if (from < to) {
    return index > from && index <= to ? index - 1 : index;
  }
  return index >= to && index < from ? index + 1 : index;
}

/**
 * Rewrites the array index of a key under `prefix` for a move of the element at
 * `from` to `to` (`foo[2].bar` -> `foo[0].bar` when index 2 is moved to 0). Keys
 * outside the array, or outside the range the move spans, are returned
 * unchanged. The rewrite is a permutation of the indices, so no two keys are
 * mapped onto one.
 */
export function rewriteKeyAfterMove(
  key: string,
  prefix: string,
  from: number,
  to: number
): string {
  const open = prefix + '[';
  if (key.startsWith(open)) {
    const match = key.slice(open.length).match(/^(\d+)(\].*$)/);
    if (match) {
      const keyIndex = parseInt(match[1], 10);
      const movedIndex = indexAfterMove(keyIndex, from, to);
      if (movedIndex !== keyIndex) {
        return prefix + '[' + movedIndex.toString() + match[2];
      }
    }
  }
  return key;
}

function applyRemoveArrayItem(working: UiWorking, prefix: string, index: number): UiWorking {
  const draft = Object.fromEntries(
    Object.entries(working.draft)
      .filter(([key]) => indexAtPrefix(key, prefix) !== index)
      .map(([key, value]) => [rewriteKeyAfterRemove(key, prefix, index), value])
  );

  const arrayMaxIndex = Object.fromEntries(
    Object.entries(working.arrayMaxIndex)
      .filter(([key]) => indexAtPrefix(key, prefix) !== index)
      .map(([key, value]) =>
        key === prefix
          ? [key, Math.max(value - 1, 0)]
          : [rewriteKeyAfterRemove(key, prefix, index), value]
      )
  );

  return { mode: 'ui', draft, arrayMaxIndex };
}

/**
 * Empties the array at `prefix`, dropping every element it holds along with any
 * pending row under it - including the array's own pending row, so what is left
 * is the array as an untouched empty one, not an empty one with a row already
 * asked for.
 */
function applyRemoveAllArrayItems(working: UiWorking, prefix: string): UiWorking {
  const draft = Object.fromEntries(
    Object.entries(working.draft).filter(([key]) => indexAtPrefix(key, prefix) === null)
  );

  const arrayMaxIndex = Object.fromEntries(
    Object.entries(working.arrayMaxIndex).filter(([key]) => !isKeyUnder(key, prefix))
  );

  return { mode: 'ui', draft, arrayMaxIndex };
}

/**
 * Moves the element at `from` to `to` within the array at `prefix`, carrying
 * everything under it - the fields of an object row, the rows of an array
 * nested in one, and the pending rows tracked for either.
 */
function applyMoveArrayItem(
  working: UiWorking,
  prefix: string,
  from: number,
  to: number
): UiWorking {
  const draft = Object.fromEntries(
    Object.entries(working.draft).map(([key, value]) => [
      rewriteKeyAfterMove(key, prefix, from, to),
      value,
    ])
  );

  const arrayMaxIndex = Object.fromEntries(
    Object.entries(working.arrayMaxIndex).map(([key, value]) => [
      rewriteKeyAfterMove(key, prefix, from, to),
      value,
    ])
  );

  return { mode: 'ui', draft, arrayMaxIndex };
}

/**
 * Puts the subtree at `keyPrefix` back to the defaults it is given, replacing
 * whatever the draft holds there rather than merging over it, so a setting the
 * defaults do not name (an array element beyond the declared length, a key a mod
 * has since dropped) does not survive the reset. Rows added but left empty are
 * dropped with it.
 */
function applyResetSetting(
  working: UiWorking,
  keyPrefix: string,
  defaults: ModSettings
): UiWorking {
  const draft = Object.fromEntries(
    Object.entries(working.draft)
      .filter(([key]) => !isKeyUnder(key, keyPrefix))
      .concat(Object.entries(defaults).filter(([key]) => isKeyUnder(key, keyPrefix)))
  );

  const arrayMaxIndex = Object.fromEntries(
    Object.entries(working.arrayMaxIndex).filter(([key]) => !isKeyUnder(key, keyPrefix))
  );

  return { mode: 'ui', draft, arrayMaxIndex };
}

// ============================================================================
// Dirtiness
// ============================================================================

/**
 * How a settings map is put in the one form its values read in, so that two maps
 * differing only in how the same values are spelled compare equal. Injected,
 * since telling one spelling of a value from another means knowing the type the
 * mod declares it with, and this module holds no schema.
 */
export type SettingsCanonicalizer = (settings: ModSettings) => ModSettings;

/**
 * Structural equality of two flat settings maps: same keys, same scalar value
 * per key. Values are `string | number` and `===` is exact, so the maps compared
 * have to be canonical ones - raw, a number 0 and a string '0' are unequal here.
 */
export function settingsEqual(a: ModSettings, b: ModSettings): boolean {
  const aKeys = Object.keys(a);
  if (aKeys.length !== Object.keys(b).length) {
    return false;
  }
  return aKeys.every(
    (key) => Object.prototype.hasOwnProperty.call(b, key) && a[key] === b[key]
  );
}

/**
 * The key of every subtree two maps differ in (see `isKeyUnder`): each key one
 * of them leaves out or holds another value at, every group, array and element
 * it sits in, and the empty key of the whole tree. So a subtree differs exactly
 * when its key is in the set, on the terms `settingsEqual` judges a whole map
 * by - and over canonical maps, for the same reason.
 */
export function changedSubtrees(a: ModSettings, b: ModSettings): Set<string> {
  const changed = new Set<string>();
  for (const key of Object.keys(a)) {
    if (!Object.prototype.hasOwnProperty.call(b, key) || a[key] !== b[key]) {
      markSubtrees(changed, key);
    }
  }
  for (const key of Object.keys(b)) {
    if (!Object.prototype.hasOwnProperty.call(a, key)) {
      markSubtrees(changed, key);
    }
  }
  return changed;
}

// Adds `key` and every subtree it is under. A key is only ever added along with
// all of those, so one found already there has the rest of the way up done too.
function markSubtrees(marked: Set<string>, key: string): void {
  for (let subtree = key; !marked.has(subtree); ) {
    marked.add(subtree);
    if (subtree === '') {
      return;
    }
    const cut = Math.max(subtree.lastIndexOf('.'), subtree.lastIndexOf('['));
    subtree = cut === -1 ? '' : subtree.slice(0, cut);
  }
}

export function isDirty(state: EditorState, canonical: SettingsCanonicalizer): boolean {
  if (state.status !== 'ready') {
    return false;
  }

  const { working, saved } = state;
  if (working.mode === 'yaml') {
    // Dirty if the buffer was hand-edited, or if it was seeded from a draft
    // that already differed from the saved baseline (e.g. switching to YAML
    // with unsaved form changes). The unedited buffer round-trips to
    // sourceDraft, so comparing that draft to saved is the content check.
    return (
      isYamlEdited(working) || !settingsEqual(canonical(working.sourceDraft), canonical(saved))
    );
  }

  // An added-but-empty array row (tracked in arrayMaxIndex for rendering)
  // materializes no keys and persists nothing, so it is not a change on its
  // own; dirtiness comes only from values that differ from the saved baseline.
  return !settingsEqual(canonical(working.draft), canonical(saved));
}

// ============================================================================
// Reads under edits
// ============================================================================

/**
 * What a setting is edited and read as a whole by: the setting itself, or for
 * one inside an array, the outermost array. Rows are keyed by index, so rows
 * taken from two sides could pair one the user removed with one moved on disk.
 */
function settingUnit(key: string): string {
  const open = key.indexOf('[');
  return open === -1 ? key : key.slice(0, open);
}

// The units two canonical maps differ in, a key one of them leaves out included.
function unitsChanged(a: ModSettings, b: ModSettings): Set<string> {
  const changed = new Set<string>();
  for (const key of new Set([...Object.keys(a), ...Object.keys(b)])) {
    const same =
      Object.prototype.hasOwnProperty.call(a, key) &&
      Object.prototype.hasOwnProperty.call(b, key) &&
      a[key] === b[key];
    if (!same) {
      changed.add(settingUnit(key));
    }
  }
  return changed;
}

/**
 * A form drawn over `base`, with the settings read since fitted in: a unit the
 * form has not edited takes what was read, and one it has keeps the edit. A row
 * added but not filled in stays, unless the read moved the array under it.
 */
function applyRead(
  working: UiWorking,
  base: ModSettings,
  read: ModSettings,
  canonical: SettingsCanonicalizer
): UiWorking {
  const canonicalBase = canonical(base);
  const edited = unitsChanged(canonical(working.draft), canonicalBase);
  const moved = unitsChanged(canonical(read), canonicalBase);

  const draft = Object.fromEntries([
    ...Object.entries(working.draft).filter(([key]) => edited.has(settingUnit(key))),
    ...Object.entries(read).filter(([key]) => !edited.has(settingUnit(key))),
  ]);

  const arrayMaxIndex = Object.fromEntries(
    Object.entries(working.arrayMaxIndex).filter(([prefix]) => {
      const unit = settingUnit(prefix);
      return edited.has(unit) || !moved.has(unit);
    })
  );

  return { mode: 'ui', draft, arrayMaxIndex };
}

// ============================================================================
// Reducer
// ============================================================================

export function editorReducer(state: EditorState, action: EditorAction): EditorState {
  if (action.type === 'loaded') {
    return { status: 'ready', saved: action.saved, working: action.working };
  }

  if (state.status !== 'ready') {
    return state;
  }

  const { working } = state;

  switch (action.type) {
    case 'changeSetting':
      if (working.mode !== 'ui') {
        return state;
      }
      return {
        ...state,
        working: {
          ...working,
          draft: { ...working.draft, [action.key]: action.value },
        },
      };

    case 'addArrayItem':
      if (working.mode !== 'ui') {
        return state;
      }
      return {
        ...state,
        working: {
          ...working,
          arrayMaxIndex: { ...working.arrayMaxIndex, [action.prefix]: action.index },
        },
      };

    case 'removeArrayItem':
      if (working.mode !== 'ui') {
        return state;
      }
      return { ...state, working: applyRemoveArrayItem(working, action.prefix, action.index) };

    case 'removeAllArrayItems':
      if (working.mode !== 'ui') {
        return state;
      }
      return { ...state, working: applyRemoveAllArrayItems(working, action.prefix) };

    case 'moveArrayItem': {
      if (working.mode !== 'ui' || action.from === action.to) {
        return state;
      }
      // A row past the last one the draft holds a key under was added but not
      // filled in. Moving it, or a row onto its place, leaves a hole that reads
      // back as the type's unset value, which a `$min` or a format can refuse.
      const materializedMax = materializedMaxIndices(working.draft).get(action.prefix) ?? -1;
      if (action.from > materializedMax || action.to > materializedMax) {
        return state;
      }
      return {
        ...state,
        working: applyMoveArrayItem(working, action.prefix, action.from, action.to),
      };
    }

    case 'resetSetting':
      if (working.mode !== 'ui') {
        return state;
      }
      return {
        ...state,
        working: applyResetSetting(working, action.keyPrefix, action.defaults),
      };

    case 'enterYamlMode':
      if (working.mode !== 'ui') {
        return state;
      }
      return {
        ...state,
        working: makeYamlWorking(action.text, working.draft),
      };

    case 'setYamlText':
      if (working.mode !== 'yaml') {
        return state;
      }
      return { ...state, working: { ...working, text: action.text } };

    case 'exitYamlMode':
      if (working.mode !== 'yaml') {
        return state;
      }
      return { ...state, working: makeUiWorking(action.draft) };

    case 'saveSucceeded': {
      if (
        working.mode === 'yaml' &&
        action.savedText !== undefined &&
        working.text === action.savedText
      ) {
        // The buffer is what was stored, so it becomes the seed the editor
        // judges against; a buffer the user moved on from during the round trip
        // keeps its own seed and stays edited.
        return {
          status: 'ready',
          saved: action.savedSettings,
          working: {
            ...working,
            seedText: working.text,
            sourceDraft: action.savedSettings,
          },
        };
      }
      return { status: 'ready', saved: action.savedSettings, working };
    }

    // Values that read the same leave everything as it is, down to the rows
    // added but not filled in. Otherwise the form takes the read wherever it
    // holds no edit, and keeps its edits, judged against the values now on disk.
    // A buffer not edited by hand is the form as text, rebuilt over the read the
    // same way; one edited by hand cannot be merged, and is kept whole.
    case 'refreshed': {
      const { settings, canonical, toYaml } = action;
      if (settingsEqual(canonical(settings), canonical(state.saved))) {
        return state;
      }
      if (working.mode === 'ui') {
        return {
          status: 'ready',
          saved: settings,
          working: applyRead(working, state.saved, settings, canonical),
        };
      }
      if (isYamlEdited(working)) {
        return { ...state, saved: settings };
      }
      const { draft } = applyRead(
        makeUiWorking(working.sourceDraft),
        state.saved,
        settings,
        canonical
      );
      const text = toYaml(draft);
      return {
        status: 'ready',
        saved: settings,
        working: text !== null ? makeYamlWorking(text, draft) : makeUiWorking(draft),
      };
    }
  }
}

// ============================================================================
// Initial YAML resolution (pure, dependency-injected)
// ============================================================================

export type ResolveInitialYamlDeps = {
  readSavedYaml: (modId: string) => string | null;
  // Null where the settings cannot be rendered as YAML at all, which is not the
  // empty document that says a mod holds no settings.
  settingsToYaml: (settings: ModSettings) => string | null;
  yamlToSettings: (
    yamlString: string,
    sourceSettings: ModSettings,
    baseline: ModSettings
  ) => { settings: ModSettings | null; error: string | null };
};

/**
 * Picks the YAML text to show when entering YAML mode. Prefers the user's saved
 * hand-formatted YAML (comments, blank lines) when it still round-trips to the
 * same settings being loaded; otherwise regenerates from the settings. Both
 * sides are normalized through settingsToYaml so formatting differences alone
 * don't force a regeneration.
 *
 * Null when the settings have no YAML rendering: there is no text to show, and
 * saved text cannot be held to settings that cannot be rendered either.
 */
export function resolveInitialYaml(
  modId: string,
  settings: ModSettings,
  deps: ResolveInitialYamlDeps
): string | null {
  const generated = deps.settingsToYaml(settings);
  if (generated === null) {
    return null;
  }

  const saved = deps.readSavedYaml(modId);
  // Ignore empty or whitespace-only saved text: it carries no formatting worth
  // restoring, and reusing it would show a blank editor in place of freshly
  // generated YAML.
  if (saved !== null && saved.trim() !== '') {
    const { settings: parsed, error } = deps.yamlToSettings(saved, settings, settings);
    if (!error && parsed && deps.settingsToYaml(parsed) === generated) {
      return saved;
    }
  }
  return generated;
}

// Exported for testing only.
export const exportedForTesting = {
  settingsEqual,
  indexAtPrefix,
  rewriteKeyAfterRemove,
  rewriteKeyAfterMove,
};
