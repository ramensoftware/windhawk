import { ConfigProvider } from 'antd';
import type { ReactNode } from 'react';
import type { Components } from 'react-markdown';
import ReactMarkdownCustom from '@app/components/ReactMarkdownCustom';
/// #if APP
import ModLink from '../ModLink';
import { getModLinkId } from '../modLinkId';
/// #endif

declare const WEBPACK_IS_APP: boolean;

/// #if APP
// A link to a mod's page on windhawk.net opens the mod here, the page being
// what this screen is the app's version of. The website is that page's own
// host, and follows the link as written.
function renderModLink(href: string, children: ReactNode) {
  const modId = getModLinkId(href);
  return modId === undefined ? undefined : (
    <ModLink modId={modId} href={href}>
      {children}
    </ModLink>
  );
}
/// #endif

interface Props {
  markdown: string;
  isCatalogMod?: boolean;
}

function ModDetailsReadme({ markdown, isCatalogMod = true }: Props) {
  // Only use custom components for catalog mods to transform image URLs: the
  // image proxy holds the images of the catalog's readmes alone.
  const customComponents: Components | undefined = !isCatalogMod ? undefined : {
    img: ({ node, src, alt, ...props }) => {
      let transformedSrc = src;

      // Transform certain image URLs to go through our image proxy. This
      // ensures that the original images are available even if they're removed
      // from the original hosting site. Also, Imgur is blocked in the UK, so
      // this makes Imgur images accessible there.
      if (src) {
        const shouldTransform =
          src.startsWith('https://i.imgur.com/') ||
          (src.startsWith('https://raw.githubusercontent.com/') &&
            !src.startsWith('https://raw.githubusercontent.com/ramensoftware/'));

        if (shouldTransform) {
          const path = src.slice('https://'.length);
          transformedSrc = `https://mods.windhawk.net/images/${path}`;
        }
      }

      return <img src={transformedSrc} alt={alt} {...props} />;
    }
  };

  return (
    <ConfigProvider direction="ltr">
      <ReactMarkdownCustom
        markdown={markdown}
        components={customComponents}
        direction="ltr"
        renderLink={WEBPACK_IS_APP ? renderModLink : undefined}
      />
    </ConfigProvider>
  );
}

export default ModDetailsReadme;
