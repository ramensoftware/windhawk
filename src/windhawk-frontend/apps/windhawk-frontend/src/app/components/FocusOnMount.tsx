import { type InputRef } from 'antd';
import { type RefObject, useEffect } from 'react';

interface Props {
  field: RefObject<InputRef | null>;
  cursor?: 'start' | 'end' | 'all';
}

/**
 * Focuses a field as this is mounted.
 *
 * Put beside the field, it runs when the field's part of the tree is drawn,
 * which can be a render later than the component holding the field's ref - an
 * antd modal mounts its body after the modal itself. The focus waits a task, as
 * antd's own autofocus does, for the components around it, whose effects run
 * after its own: a modal settling focus of its own, a portal attaching what it
 * holds to the document.
 */
export function FocusOnMount({ field, cursor }: Props) {
  useEffect(() => {
    const timeout = setTimeout(() => field.current?.focus({ cursor }));
    return () => clearTimeout(timeout);
  }, [field, cursor]);

  return null;
}
