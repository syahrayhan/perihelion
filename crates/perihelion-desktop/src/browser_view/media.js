// Reports a camera or microphone the page was refused: when macOS refuses Perihelion, WebKit
// says so to the page alone and asks Perihelion nothing. The main frame only.
(() => {
  const media = navigator.mediaDevices;
  if (!media?.getUserMedia || window.__perihelionMedia) return;
  window.__perihelionMedia = true;
  const real = media.getUserMedia.bind(media);
  media.getUserMedia = (wanted) =>
    real(wanted).catch((error) => {
      if (error?.name === "NotAllowedError") {
        const devices = [wanted?.video && "camera", wanted?.audio && "microphone"];
        try {
          window.ipc.postMessage(
            JSON.stringify({ kind: "media-refused", text: devices.filter(Boolean).join() }),
          );
        } catch (_) {}
      }
      throw error;
    });
})();
