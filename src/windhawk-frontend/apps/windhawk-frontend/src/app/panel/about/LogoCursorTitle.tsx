import { type PointerEvent, type ReactNode, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import styled, { createGlobalStyle } from 'styled-components';
import logo from '../assets/logo-white.svg';

const RAPID_CLICK_COUNT = 5;
const RAPID_CLICK_WINDOW_MS = 2000;

// Content that moves under a still pointer swaps the cursor for whatever is
// now under it, while the logo stays up until the pointer next moves; hiding
// the cursor document-wide keeps the two from showing together.
const HideSystemCursor = createGlobalStyle`
  html,
  body,
  body * {
    cursor: none !important;
  }
`;

const CursorLogo = styled.div`
  position: fixed;
  width: 32px;
  height: 32px;
  margin: -16px 0 0 -16px;
  pointer-events: none;

  // The title text is drawn in the logo color, so a halo in the page color
  // keeps the logo readable where it passes over it.
  filter: drop-shadow(0 0 1px var(--whui-background-color))
    drop-shadow(0 0 1px var(--whui-background-color));

  @media (forced-colors: active) {
    filter: drop-shadow(0 0 1px Canvas) drop-shadow(0 0 1px Canvas);
  }
`;

const CursorLogoMark = styled.div`
  width: 100%;
  height: 100%;
  background-color: var(--whui-logo-color);
  -webkit-mask: url(${logo}) center / contain no-repeat;
  mask: url(${logo}) center / contain no-repeat;
  transition: transform 0.6s ease-out;

  // Forced colors paints background-color as Canvas, which would leave no
  // cursor at all.
  @media (forced-colors: active) {
    background-color: CanvasText;
  }
`;

type Props = {
  children: ReactNode;
  onRapidClicks: () => void;
};

// A heading whose text swaps the mouse cursor for the Windhawk logo, gives the
// logo a turn on every click, and reports a burst of clicks in quick succession.
export function LogoCursorTitle({ children, onRapidClicks }: Props) {
  const [pointer, setPointer] = useState<{ x: number; y: number } | null>(null);
  const [turns, setTurns] = useState(0);
  const clickTimes = useRef<number[]>([]);

  const trackPointer = (event: PointerEvent) => {
    // A touch has no cursor to stand in for.
    if (event.pointerType !== 'touch') {
      setPointer({ x: event.clientX, y: event.clientY });
    }
  };

  const onClick = () => {
    setTurns((n) => n + 1);

    const now = performance.now();
    const recent = clickTimes.current.filter(
      (time) => now - time < RAPID_CLICK_WINDOW_MS
    );
    recent.push(now);
    if (recent.length >= RAPID_CLICK_COUNT) {
      clickTimes.current = [];
      onRapidClicks();
    } else {
      clickTimes.current = recent;
    }
  };

  return (
    <>
      <h1>
        <span
          onPointerEnter={trackPointer}
          onPointerMove={trackPointer}
          onPointerLeave={() => setPointer(null)}
          // Keeps repeated clicks from selecting the title word by word.
          onMouseDown={(event) => event.detail > 1 && event.preventDefault()}
          onClick={onClick}
        >
          {children}
        </span>
      </h1>
      {pointer && (
        <>
          <HideSystemCursor />
          {/* Under a transformed ancestor, position: fixed would follow the
              transform rather than the viewport the pointer is measured in. */}
          {createPortal(
            <CursorLogo
              data-testid="about-logo-cursor"
              style={{ left: pointer.x, top: pointer.y }}
            >
              <CursorLogoMark style={{ transform: `rotate(${turns}turn)` }} />
            </CursorLogo>,
            document.body
          )}
        </>
      )}
    </>
  );
}
