import type { ResizeDirection, WindowApi } from "./api";

// The window is frameless (`decorations:false`), and on Linux the compositor gives a frameless window no
// resize border. Thin invisible strips along the edges and corners start the resize (`startResizeDragging`).
// Rendered only on Linux; Windows keeps its own frame handling.
const EDGES: { dir: ResizeDirection; className: string }[] = [
  { dir: "North", className: "resize-n" },
  { dir: "South", className: "resize-s" },
  { dir: "East", className: "resize-e" },
  { dir: "West", className: "resize-w" },
  { dir: "NorthEast", className: "resize-ne" },
  { dir: "NorthWest", className: "resize-nw" },
  { dir: "SouthEast", className: "resize-se" },
  { dir: "SouthWest", className: "resize-sw" },
];

export default function ResizeEdges({ win }: { win: WindowApi }) {
  if (!win.startResize) return null;
  return (
    <>
      {EDGES.map((e) => (
        <div
          key={e.dir}
          className={`resize-edge ${e.className}`}
          aria-hidden="true"
          onMouseDown={(ev) => {
            if (ev.button !== 0) return;
            ev.preventDefault();
            win.startResize!(e.dir);
          }}
        />
      ))}
    </>
  );
}
