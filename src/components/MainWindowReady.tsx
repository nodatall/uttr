import { useEffect } from "react";
import { emitTo, listen } from "@tauri-apps/api/event";
import { platform } from "@tauri-apps/plugin-os";

// Mount with the page itself, never with the startup or Suspense fallback.
export function MainWindowReady() {
  useEffect(() => {
    if (platform() !== "macos") return;
    let disposed = false;
    let frame = 0;
    const listener = listen<number>(
      "main-window-present",
      ({ payload }) => {
        if (disposed) return;
        cancelAnimationFrame(frame);
        const started = performance.now();
        const paint = () => {
          // Let local History, Models and font loading settle, without blocking
          // a slow or failed read from showing its own progress / retry UI.
          if (
            performance.now() - started < 500 &&
            (document.fonts.status === "loading" ||
              document.querySelector("[data-page-loading]"))
          ) {
            frame = requestAnimationFrame(paint);
            return;
          }
          // The first callback runs before paint. Acknowledge on the next frame.
          frame = requestAnimationFrame(() => {
            void emitTo("main", "main-window-painted", payload).catch(
              console.error,
            );
          });
        };
        frame = requestAnimationFrame(paint);
      },
      { target: "main" },
    );

    // The native open request can predate the first React commit.
    void listener
      .then(() => {
        if (!disposed) return emitTo("main", "main-window-ready");
      })
      .catch(console.error);

    return () => {
      disposed = true;
      cancelAnimationFrame(frame);
      void listener.then((unlisten) => unlisten()).catch(console.error);
    };
  }, []);

  return null;
}
