import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import type { RemoteAccessState } from '../../../types/remoteAccess';
import RemoteAccessSection from './RemoteAccessSection';

const off: RemoteAccessState = {
  relay: 'wss://relay.test',
  folder: '/work',
  status: 'off',
  error: null,
  phones: [],
  pairing: null,
};
const phone = { id: 'a', label: 'Sam’s iPhone', connected: true };

describe('RemoteAccessSection', () => {
  let change: (state: RemoteAccessState) => void;
  const electron = {
    getRemoteAccess: vi.fn(),
    onRemoteAccessChange: vi.fn(),
    configureRemoteAccess: vi.fn(),
    setRemoteAccessEnabled: vi.fn(),
    pairPhone: vi.fn(),
    cancelPairing: vi.fn(),
    revokePhone: vi.fn(),
  };

  beforeEach(() => {
    vi.resetAllMocks();
    electron.onRemoteAccessChange.mockImplementation((callback) => {
      change = callback;
      return () => {};
    });
    Object.assign(window.electron, electron);
    // jsdom doesn't have it.
    window.HTMLElement.prototype.scrollIntoView = vi.fn();
  });

  const show = async (state: RemoteAccessState) => {
    electron.getRemoteAccess.mockResolvedValue(state);
    render(<RemoteAccessSection />, { wrapper: IntlTestWrapper });
    await screen.findByRole('switch');
  };

  it('needs a relay before it can be turned on, and saves it first', async () => {
    await show({ ...off, relay: '' });
    expect(screen.getByRole('switch')).toBeDisabled();
    expect(screen.getByRole('status')).toHaveTextContent('Enter a relay address above');
    expect(screen.queryByText('Paired phones')).not.toBeInTheDocument();

    fireEvent.change(screen.getByLabelText('Relay address'), { target: { value: 'wss://new' } });
    expect(screen.getByRole('status')).toHaveTextContent('Off. No phone can connect.');
    fireEvent.click(screen.getByRole('switch'));
    await waitFor(() => expect(electron.setRemoteAccessEnabled).toHaveBeenCalledWith(true));
    expect(electron.configureRemoteAccess).toHaveBeenCalledWith({
      relay: 'wss://new',
      folder: '/work',
    });
  });

  it('shows the pairing code until it expires', async () => {
    await show({ ...off, status: 'online' });
    fireEvent.click(screen.getByRole('button', { name: 'Pair a phone' }));
    expect(electron.pairPhone).toHaveBeenCalledOnce();

    const ready = { step: 'ready', code: 'secret', picture: '<svg/>' } as const;
    const pairing = { ...ready, expiresAt: Date.now() + 60_000 };
    act(() => change({ ...off, status: 'online', pairing }));
    expect(screen.getByRole('img', { name: 'Pairing QR code' })).toHaveAttribute(
      'src',
      'data:image/svg+xml,%3Csvg%2F%3E'
    );

    act(() =>
      change({ ...off, status: 'online', pairing: { ...ready, expiresAt: Date.now() - 1 } })
    );
    expect(screen.queryByRole('img')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Copy code' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'New code' })).toBeInTheDocument();
  });

  it('removes a phone only after confirming', async () => {
    await show({ ...off, status: 'online', phones: [phone] });
    expect(screen.getByText('Connected')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Remove Sam’s iPhone' }));
    expect(electron.revokePhone).not.toHaveBeenCalled();
    fireEvent.click(await screen.findByRole('button', { name: 'Remove' }));
    expect(electron.revokePhone).toHaveBeenCalledExactlyOnceWith('a');
  });

  it('says why it stopped', async () => {
    await show({ ...off, status: 'failed', error: 'no relay' });
    expect(screen.getByRole('status')).toHaveTextContent('Remote access stopped: no relay');
    expect(screen.getByRole('switch')).not.toBeChecked();
  });
});
