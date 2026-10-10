// Platform limits: Discord message content = 2000; Telegram sendMessage = 4096.
// WhatsApp uses a conservative application size, not its platform maximum.
const limits = { discord: 2000, telegram: 4096, whatsapp: 4000 };
const deliveries = new Map();

export function splitText(text, limit) {
  if (!Number.isInteger(limit) || limit < 64) throw new Error("Invalid message chunk limit");
  text = String(text ?? "");
  if (text.length <= limit) return [text];
  const chunks = [];
  for (let start = 0; start < text.length;) {
    let end = Math.min(start + limit - 32, text.length);
    if (end < text.length && /[\uD800-\uDBFF]/.test(text[end - 1])) end--;
    chunks.push(text.slice(start, end)); start = end;
  }
  return chunks.map((chunk, index) => `[${index + 1}/${chunks.length}]\n${chunk}`);
}

export async function sendTextParts(adapter, bridge, body) {
  if (body.voiceNotePath) return adapter.send(body);
  const parts = splitText(body.text, limits[bridge]);
  const now = Date.now();
  for (const [key, delivery] of deliveries) if (now - delivery.at > 86400000) deliveries.delete(key);
  const key = body.deliveryId ? JSON.stringify([bridge, body.chatId, body.deliveryId]) : null;
  let delivery = key && deliveries.get(key);
  if (delivery && delivery.text !== body.text) throw new Error("Delivery identity was reused for different content");
  if (delivery?.busy) throw new Error("Delivery is already in progress; retry later");
  if (!delivery) {
    delivery = { text: body.text, index: 0, partCount: parts.length, ids: [], at: now, busy: false };
    if (key) {
      if (deliveries.size >= 500) {
        const completed = [...deliveries].find(([, d]) => d.index >= d.partCount && !d.busy);
        if (completed) deliveries.delete(completed[0]);
        else throw new Error("Delivery cache is full; retry later");
      }
      deliveries.set(key, delivery);
    }
  }
  delivery.busy = true;
  try {
    while (delivery.index < parts.length) {
      const result = await adapter.send({ ...body, text: parts[delivery.index] });
      delivery.ids.push(...(result?.providerMessageIds ?? [])); delivery.index++;
    }
    return { partCount: parts.length, providerMessageIds: delivery.ids };
  } finally { delivery.busy = false; }
}
