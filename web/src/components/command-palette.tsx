// SPDX-License-Identifier: AGPL-3.0-only

import { useEffect, useMemo, useRef, useState } from "react";

import { Dialog } from "./dialog";
import { Icon, type IconName } from "./icons";

export type Destination = { label: string; group: string; icon: IconName; go: () => void };

/**
 * Ctrl/⌘ K: type a few letters of a screen, press Enter. Thirty-odd screens sit behind one
 * sidebar, and a keyboard is faster than a scroll. It is a native dialog with a listbox, so the
 * focus trap, Escape and the inert page behind it are the browser's.
 */
export function CommandPalette({
  open,
  onClose,
  destinations,
}: {
  open: boolean;
  onClose: () => void;
  destinations: Destination[];
}) {
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const input = useRef<HTMLInputElement>(null);

  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return destinations;
    return destinations.filter((d) => `${d.group} ${d.label}`.toLowerCase().includes(q));
  }, [destinations, query]);

  useEffect(() => {
    if (open) {
      setQuery("");
      setActive(0);
    }
  }, [open]);
  useEffect(() => setActive(0), [query]);

  const choose = (d: Destination | undefined) => {
    if (!d) return;
    onClose();
    d.go();
  };

  return (
    <Dialog open={open} onClose={onClose} title="Search screens" className="p-0">
      <div className="px-4 pt-3 pb-2">
        <input
          ref={input}
          autoFocus
          type="text"
          role="combobox"
          aria-expanded="true"
          aria-controls="palette-list"
          aria-activedescendant={shown[active] ? `palette-${active}` : undefined}
          aria-label="Search screens"
          placeholder="Search screens"
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "ArrowDown") {
              e.preventDefault();
              setActive((a) => Math.min(a + 1, shown.length - 1));
            } else if (e.key === "ArrowUp") {
              e.preventDefault();
              setActive((a) => Math.max(a - 1, 0));
            } else if (e.key === "Enter") {
              e.preventDefault();
              choose(shown[active]);
            }
          }}
          className="w-full rounded-md border-0 bg-transparent px-2 py-2 text-md outline-none placeholder:text-fg-subtle"
        />
      </div>
      <ul
        id="palette-list"
        role="listbox"
        aria-label="Screens"
        className="m-0 max-h-80 list-none overflow-y-auto border-t border-border p-2"
      >
        {shown.length === 0 ? (
          <li role="presentation" className="px-3 py-6 text-center text-fg-muted">
            Nothing matches.
          </li>
        ) : (
          shown.map((d, i) => (
            <li
              key={d.label}
              id={`palette-${i}`}
              role="option"
              aria-selected={i === active}
              onMouseMove={() => setActive(i)}
              onClick={() => choose(d)}
              className={
                "flex cursor-pointer items-center gap-3 rounded-md px-3 py-2 " +
                (i === active ? "bg-accent-subtle text-accent-text" : "text-fg")
              }
            >
              <Icon name={d.icon} />
              <span className="flex-1">{d.label}</span>
              <span className="text-xs text-fg-muted">{d.group}</span>
            </li>
          ))
        )}
      </ul>
    </Dialog>
  );
}
