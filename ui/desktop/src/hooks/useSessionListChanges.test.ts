import { renderHook } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AppEvents } from '../constants/events';
import { useSessionListChanges } from './useSessionListChanges';

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

const change = () => window.dispatchEvent(new CustomEvent(AppEvents.SESSION_LIST_CHANGED));

it('refreshes once for a burst of changes, and not after unmounting', () => {
  const refresh = vi.fn();
  const { unmount } = renderHook(() => useSessionListChanges(refresh));
  change();
  change();
  vi.runAllTimers();
  expect(refresh).toHaveBeenCalledOnce();

  change();
  unmount();
  vi.runAllTimers();
  expect(refresh).toHaveBeenCalledOnce();
});
