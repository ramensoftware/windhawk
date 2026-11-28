import type { ComponentPropsWithRef } from 'react';
import styled from 'styled-components';

import localModIcon from '../assets/local-mod-icon.svg';

// A crossed-out cloud: a mod written on this machine.
//
// The asset is a solid white glyph, which disappears on the light theme's background, so
// it is painted as a mask tinted with currentColor rather than drawn as an image - the
// glyph then follows the text color of whatever surface it sits on. Forced colors rewrites
// background-color to Canvas, which would erase it, but honors the system color keywords
// as authored, so restate the tint from CanvasText there.
export const LocalModIcon = styled.span.attrs({ role: 'img' })`
  display: inline-block;
  flex: none;
  width: 24px;
  height: 24px;
  background-color: currentColor;
  -webkit-mask: url(${localModIcon}) no-repeat center / contain;
  mask: url(${localModIcon}) no-repeat center / contain;
  cursor: help;

  @media (forced-colors: active) {
    background-color: CanvasText;
  }
`;

const ExternalModSvg = styled.svg`
  flex: none;
  width: 24px;
  height: 24px;
  cursor: help;

  > .shield {
    fill: var(--whui-external-mod-icon);
    stroke: var(--whui-external-mod-icon-edge);
  }

  > .mark {
    fill: var(--whui-external-mod-icon-mark);
  }

  @media (forced-colors: active) {
    > .shield {
      fill: CanvasText;
      stroke: CanvasText;
    }

    > .mark {
      fill: Canvas;
    }
  }
`;

// A yellow warning shield: a mod waiting for review, which nobody has reviewed. Drawn
// inline, as its shield and its mark take colors of their own.
export function ExternalModIcon(props: ComponentPropsWithRef<'svg'>) {
  return (
    <ExternalModSvg role="img" viewBox="0 0 1024 1024" {...props}>
      <path
        className="shield"
        strokeWidth={56}
        strokeLinejoin="round"
        d="M 512 64 L 872 196 L 872 476 C 872 706 716 884 512 960 C 308 884 152 706 152 476 L 152 196 Z"
      />
      <path
        className="mark"
        d="M 512 248 C 487.7 248 468 267.7 468 292 L 468 572 C 468 596.3 487.7 616 512 616 C 536.3 616 556 596.3 556 572 L 556 292 C 556 267.7 536.3 248 512 248 Z M 512 664 C 483.3 664 460 687.3 460 716 C 460 744.7 483.3 768 512 768 C 540.7 768 564 744.7 564 716 C 564 687.3 540.7 664 512 664 Z"
      />
    </ExternalModSvg>
  );
}
