import { createContext } from "react";

/** The session hosting the model-authored map. Never route map links to the
 * operating-system browser when the Code Dweller session browser exists. */
export const CavemanBrowserContext = createContext<string | null>(null);
