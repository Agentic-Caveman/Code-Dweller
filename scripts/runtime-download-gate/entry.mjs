import catalog from "./catalog.json" with { type: "json" };
import { makeHandler } from "./worker.mjs";
export default { fetch: makeHandler(catalog) };
