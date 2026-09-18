import { useEffect, useRef } from "react";
import QRCode from "qrcode";

/** Renders the raw Baileys QR payload string client-side; pre-rendered
 * images never cross the IPC boundary. */
export function WhatsappQrCanvas({ payload }: { payload: string }) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  useEffect(() => {
    if (canvasRef.current) {
      void QRCode.toCanvas(canvasRef.current, payload, { width: 196, margin: 1 }).catch(() => undefined);
    }
  }, [payload]);
  return <canvas ref={canvasRef} className="rounded-panel bg-white p-1" data-messaging-qr-canvas="true" />;
}
