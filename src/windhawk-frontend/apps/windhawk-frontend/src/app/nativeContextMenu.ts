// Items the page adds to the Tauri shell's native context menu. WebView2 raises
// that menu in the shell, which cannot tell what was right-clicked, so the shell
// asks the page through window.__WINDHAWK_CONTEXT_MENU__: items() as the menu
// opens, for check boxes to add below the edit commands, and select() with the
// key of the one picked.

export type ContextMenuCheckItem = {
  key: string;
  label: string;
  checked: boolean;
  onClick: () => void;
};

type ShellContextMenu = {
  items: () => Omit<ContextMenuCheckItem, 'onClick'>[];
  select: (key: string) => void;
};

declare global {
  interface Window {
    __WINDHAWK_CONTEXT_MENU__?: ShellContextMenu;
  }
}

const registered = new Map<Element, ContextMenuCheckItem[]>();
let menuTarget: EventTarget | null = null;
let menuItems: ContextMenuCheckItem[] = [];

function itemsFor(target: EventTarget | null) {
  let element = target instanceof Element ? target : null;
  for (; element; element = element.parentElement) {
    const items = registered.get(element);
    if (items) {
      return items;
    }
  }
  return [];
}

let installed = false;

function install() {
  if (installed) {
    return;
  }
  installed = true;

  // The page sees the contextmenu event before the shell raises its menu, so
  // the target is in place by the time items() is called.
  document.addEventListener(
    'contextmenu',
    (e) => {
      menuTarget = e.target;
    },
    true
  );

  window.__WINDHAWK_CONTEXT_MENU__ = {
    items: () => {
      menuItems = itemsFor(menuTarget);
      return menuItems.map(({ key, label, checked }) => ({ key, label, checked }));
    },
    select: (key) => {
      menuItems.find((item) => item.key === key)?.onClick();
    },
  };
}

/**
 * Offers the items in the shell's menu for a right-click on the element or
 * anything inside it, until the returned function is called.
 */
export function registerNativeContextMenuItems(
  element: Element,
  items: ContextMenuCheckItem[]
): () => void {
  install();
  registered.set(element, items);
  return () => {
    registered.delete(element);
  };
}
