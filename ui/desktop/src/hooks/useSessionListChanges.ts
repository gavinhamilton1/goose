import { useEffect } from 'react';
import { AppEvents } from '../constants/events';

const QUIET_MS = 250;

/** Calls `refresh` once another window or a paired phone has changed the list of chats. */
export function useSessionListChanges(refresh: () => void): void {
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const refreshSoon = () => {
      clearTimeout(timer);
      timer = setTimeout(refresh, QUIET_MS);
    };
    window.addEventListener(AppEvents.SESSION_LIST_CHANGED, refreshSoon);
    return () => {
      clearTimeout(timer);
      window.removeEventListener(AppEvents.SESSION_LIST_CHANGED, refreshSoon);
    };
  }, [refresh]);
}
