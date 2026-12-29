export interface RemotePhone {
  id: string;
  label: string;
  connected: boolean;
}

export type RemotePairing =
  | { step: 'preparing' }
  | { step: 'ready'; code: string; picture: string; expiresAt: number }
  | { step: 'approving'; label: string }
  | { step: 'failed'; message: string };

export type RemoteAccessStatus = 'off' | 'starting' | 'online' | 'offline' | 'stopping' | 'failed';

export interface RemoteAccessConfig {
  relay: string;
  folder: string;
}

export interface RemoteAccessState extends RemoteAccessConfig {
  status: RemoteAccessStatus;
  error: string | null;
  phones: RemotePhone[];
  pairing: RemotePairing | null;
}

export const isRemoteAccessOn = (status: RemoteAccessStatus): boolean =>
  status === 'starting' || status === 'online' || status === 'offline';
