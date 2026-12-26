// What the signed-in user may use. The server decides, with the same policies
// that it applies to every call; the console only leaves out what would be
// refused. Hiding something here protects nothing by itself.

import { createContext, useContext } from "react";
import type { Session } from "./api";

export type Can = (action: string) => boolean;

export const canOf = (session: Session): Can => {
  const list = new Set(session.permissions);
  return (action) => list.has(action);
};

const Context = createContext<Can>(() => false);
export const CanProvider = Context.Provider;
export const useCan = () => useContext(Context);
