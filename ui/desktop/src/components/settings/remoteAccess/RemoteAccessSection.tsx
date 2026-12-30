import { useEffect, useRef, useState } from 'react';
import { AlertCircle, Check, Copy, Smartphone } from 'lucide-react';
import { Button } from '../../ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '../../ui/card';
import { ConfirmationModal } from '../../ui/ConfirmationModal';
import { Input } from '../../ui/input';
import { Switch } from '../../ui/switch';
import { defineMessages, useIntl } from '../../../i18n';
import {
  isRemoteAccessOn,
  type RemoteAccessState,
  type RemotePairing,
  type RemotePhone,
} from '../../../types/remoteAccess';
import { errorMessage } from '../../../utils/conversionUtils';

const i18n = defineMessages({
  title: {
    id: 'remoteAccessSection.title',
    defaultMessage: 'Remote access',
  },
  description: {
    id: 'remoteAccessSection.description',
    defaultMessage:
      'Chat with goose on this computer from the Gosling app on your phone. It works while Goose is open and this computer is awake.',
  },
  warning: {
    id: 'remoteAccessSection.warning',
    defaultMessage:
      'A paired phone can have goose run commands and change files on this computer. In Autonomous mode, goose does this without asking.',
  },
  enable: {
    id: 'remoteAccessSection.enable',
    defaultMessage: 'Allow remote access',
  },
  statusOff: {
    id: 'remoteAccessSection.statusOff',
    defaultMessage: 'Off. No phone can connect.',
  },
  relayNeeded: {
    id: 'remoteAccessSection.relayNeeded',
    defaultMessage: 'Enter a relay address above to turn this on.',
  },
  statusStarting: {
    id: 'remoteAccessSection.statusStarting',
    defaultMessage: 'Starting…',
  },
  statusOnline: {
    id: 'remoteAccessSection.statusOnline',
    defaultMessage: 'On. Paired phones can connect.',
  },
  statusOffline: {
    id: 'remoteAccessSection.statusOffline',
    defaultMessage: 'Can’t reach the relay. Trying again…',
  },
  statusStopping: {
    id: 'remoteAccessSection.statusStopping',
    defaultMessage: 'Stopping tasks started from phones…',
  },
  statusFailed: {
    id: 'remoteAccessSection.statusFailed',
    defaultMessage: 'Remote access stopped: {message}',
  },
  relay: {
    id: 'remoteAccessSection.relay',
    defaultMessage: 'Relay address',
  },
  relayHelp: {
    id: 'remoteAccessSection.relayHelp',
    defaultMessage:
      'Passes encrypted messages between this computer and your phones. It can’t read them. Changing it means pairing your phones again.',
  },
  folder: {
    id: 'remoteAccessSection.folder',
    defaultMessage: 'Folder for phone chats',
  },
  folderHelp: {
    id: 'remoteAccessSection.folderHelp',
    defaultMessage: 'goose starts here, but its commands can reach other folders too.',
  },
  chooseFolder: {
    id: 'remoteAccessSection.chooseFolder',
    defaultMessage: 'Choose…',
  },
  lockedHelp: {
    id: 'remoteAccessSection.lockedHelp',
    defaultMessage: 'Turn remote access off to change this.',
  },
  phones: {
    id: 'remoteAccessSection.phones',
    defaultMessage: 'Paired phones',
  },
  phonesDescription: {
    id: 'remoteAccessSection.phonesDescription',
    defaultMessage:
      'Paired phones show the same chats as this app. They can read and continue all of them.',
  },
  noPhones: {
    id: 'remoteAccessSection.noPhones',
    defaultMessage: 'No phones are paired yet.',
  },
  connected: {
    id: 'remoteAccessSection.connected',
    defaultMessage: 'Connected',
  },
  notConnected: {
    id: 'remoteAccessSection.notConnected',
    defaultMessage: 'Not connected',
  },
  remove: {
    id: 'remoteAccessSection.remove',
    defaultMessage: 'Remove',
  },
  removePhone: {
    id: 'remoteAccessSection.removePhone',
    defaultMessage: 'Remove {label}',
  },
  removeTitle: {
    id: 'remoteAccessSection.removeTitle',
    defaultMessage: 'Remove “{label}”?',
  },
  removeMessage: {
    id: 'remoteAccessSection.removeMessage',
    defaultMessage:
      'It is disconnected at once and its running tasks stop. To use it again, you have to pair it again.',
  },
  cancel: {
    id: 'remoteAccessSection.cancel',
    defaultMessage: 'Cancel',
  },
  pair: {
    id: 'remoteAccessSection.pair',
    defaultMessage: 'Pair a phone',
  },
  preparing: {
    id: 'remoteAccessSection.preparing',
    defaultMessage: 'Getting a pairing code…',
  },
  scan: {
    id: 'remoteAccessSection.scan',
    defaultMessage: 'Scan this with Gosling, or copy the code and paste it there.',
  },
  scanWarning: {
    id: 'remoteAccessSection.scanWarning',
    defaultMessage: 'Don’t share it. It works once, and you still have to allow the phone here.',
  },
  pictureLabel: {
    id: 'remoteAccessSection.pictureLabel',
    defaultMessage: 'Pairing QR code',
  },
  timeLeft: {
    id: 'remoteAccessSection.timeLeft',
    defaultMessage: '{seconds, plural, one {# second left} other {# seconds left}}',
  },
  copy: {
    id: 'remoteAccessSection.copy',
    defaultMessage: 'Copy code',
  },
  copied: {
    id: 'remoteAccessSection.copied',
    defaultMessage: 'Copied',
  },
  expired: {
    id: 'remoteAccessSection.expired',
    defaultMessage: 'This code has expired.',
  },
  newCode: {
    id: 'remoteAccessSection.newCode',
    defaultMessage: 'New code',
  },
  approving: {
    id: 'remoteAccessSection.approving',
    defaultMessage: '“{label}” wants to pair. Compare the number in the window that just opened.',
  },
  pairingFailed: {
    id: 'remoteAccessSection.pairingFailed',
    defaultMessage: 'Couldn’t get a pairing code: {message}',
  },
});

const statusMessages = {
  off: i18n.statusOff,
  starting: i18n.statusStarting,
  online: i18n.statusOnline,
  offline: i18n.statusOffline,
  stopping: i18n.statusStopping,
  failed: i18n.statusFailed,
};

export default function RemoteAccessSection() {
  const [state, setState] = useState<RemoteAccessState | null>(null);

  useEffect(() => {
    let changed = false;
    const unsubscribe = window.electron.onRemoteAccessChange((next) => {
      changed = true;
      setState(next);
    });
    void window.electron.getRemoteAccess().then((initial) => {
      if (!changed) {
        setState(initial);
      }
    });
    return unsubscribe;
  }, []);

  return state && <RemoteAccessCards state={state} />;
}

function RemoteAccessCards({ state }: { state: RemoteAccessState }) {
  const intl = useIntl();
  const [relay, setRelay] = useState(state.relay);
  const [problem, setProblem] = useState<string | null>(null);
  const isOn = isRemoteAccessOn(state.status);
  const isLocked = isOn || state.status === 'stopping';
  const needsRelay = !isOn && !relay.trim();

  const attempt = async (action: () => Promise<void>) => {
    setProblem(null);
    try {
      await action();
    } catch (error) {
      setProblem(errorMessage(error));
    }
  };

  const configure = (folder: string) => window.electron.configureRemoteAccess({ relay, folder });

  const toggle = (enabled: boolean) =>
    attempt(async () => {
      if (enabled) {
        await configure(state.folder);
      }
      await window.electron.setRemoteAccessEnabled(enabled);
    });

  const chooseFolder = () =>
    attempt(async () => {
      const { canceled, filePaths } = await window.electron.directoryChooser();
      if (!canceled && filePaths[0]) {
        await configure(filePaths[0]);
      }
    });

  return (
    <div className="space-y-4 pb-8 pr-4">
      <Card className="pb-2">
        <CardHeader className="pb-0">
          <CardTitle>{intl.formatMessage(i18n.title)}</CardTitle>
          <CardDescription>{intl.formatMessage(i18n.description)}</CardDescription>
        </CardHeader>
        <CardContent className="space-y-4 px-4 pt-4">
          <div className="space-y-2">
            <label htmlFor="remote-access-relay" className="text-xs text-text-primary">
              {intl.formatMessage(i18n.relay)}
            </label>
            <Input
              id="remote-access-relay"
              type="url"
              placeholder="wss://relay.example.com"
              value={relay}
              onChange={(event) => setRelay(event.target.value)}
              onBlur={() => {
                if (!isLocked) {
                  void attempt(() => configure(state.folder));
                }
              }}
              disabled={isLocked}
            />
            <p className="text-xs text-text-secondary">
              {intl.formatMessage(i18n.relayHelp)} {isLocked && intl.formatMessage(i18n.lockedHelp)}
            </p>
          </div>

          <div className="flex items-center justify-between">
            <div>
              <h3 id="remote-access-switch" className="text-xs text-text-primary">
                {intl.formatMessage(i18n.enable)}
              </h3>
              <p role="status" className="mt-[2px] max-w-md text-xs text-text-secondary">
                {needsRelay && state.status === 'off'
                  ? intl.formatMessage(i18n.relayNeeded)
                  : intl.formatMessage(statusMessages[state.status], { message: state.error })}
              </p>
            </div>
            <Switch
              aria-labelledby="remote-access-switch"
              checked={isOn}
              onCheckedChange={(checked) => void toggle(checked)}
              disabled={state.status === 'stopping' || needsRelay}
              variant="mono"
            />
          </div>
          {problem && <Problem text={problem} />}

          <div className="rounded-md border border-amber-200 bg-amber-50 p-3 dark:border-amber-800 dark:bg-amber-950">
            <p className="text-xs text-amber-800 dark:text-amber-200">
              {intl.formatMessage(i18n.warning)}
            </p>
          </div>
        </CardContent>
      </Card>

      {isOn && <PhonesCard state={state} />}

      <Card className="pb-2">
        <CardHeader className="pb-0">
          <CardTitle>{intl.formatMessage(i18n.folder)}</CardTitle>
          <CardDescription>
            {intl.formatMessage(i18n.folderHelp)} {isLocked && intl.formatMessage(i18n.lockedHelp)}
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4 px-4 pt-4">
          <div className="flex items-center gap-2">
            <span className="min-w-0 flex-1 truncate font-mono text-xs">{state.folder}</span>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void chooseFolder()}
              disabled={isLocked}
            >
              {intl.formatMessage(i18n.chooseFolder)}
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>
  );
}

function PhonesCard({ state }: { state: RemoteAccessState }) {
  const intl = useIntl();
  const [removing, setRemoving] = useState<RemotePhone | null>(null);

  return (
    <Card className="pb-2">
      <CardHeader className="pb-0">
        <CardTitle>{intl.formatMessage(i18n.phones)}</CardTitle>
        <CardDescription>{intl.formatMessage(i18n.phonesDescription)}</CardDescription>
      </CardHeader>
      <CardContent className="space-y-4 px-4 pt-4">
        {state.phones.length === 0 ? (
          <p className="text-xs text-text-secondary">{intl.formatMessage(i18n.noPhones)}</p>
        ) : (
          <ul className="space-y-2">
            {state.phones.map((phone) => (
              <li key={phone.id} className="flex items-center gap-3">
                <Smartphone className="h-5 w-5 text-text-secondary" />
                <div className="min-w-0 flex-1">
                  <p className="truncate text-sm">{phone.label}</p>
                  <p className="text-xs text-text-secondary">
                    {intl.formatMessage(phone.connected ? i18n.connected : i18n.notConnected)}
                  </p>
                </div>
                <Button
                  variant="secondary"
                  size="sm"
                  aria-label={intl.formatMessage(i18n.removePhone, { label: phone.label })}
                  onClick={() => setRemoving(phone)}
                >
                  {intl.formatMessage(i18n.remove)}
                </Button>
              </li>
            ))}
          </ul>
        )}
        {state.pairing ? (
          <Pairing pairing={state.pairing} />
        ) : (
          <Button
            size="sm"
            onClick={() => void window.electron.pairPhone()}
            disabled={state.status !== 'online'}
          >
            {intl.formatMessage(i18n.pair)}
          </Button>
        )}
      </CardContent>
      <ConfirmationModal
        isOpen={removing !== null}
        title={intl.formatMessage(i18n.removeTitle, { label: removing?.label })}
        message={intl.formatMessage(i18n.removeMessage)}
        confirmLabel={intl.formatMessage(i18n.remove)}
        cancelLabel={intl.formatMessage(i18n.cancel)}
        confirmVariant="destructive"
        onCancel={() => setRemoving(null)}
        onConfirm={() => {
          if (removing) {
            void window.electron.revokePhone(removing.id);
          }
          setRemoving(null);
        }}
      />
    </Card>
  );
}

function Pairing({ pairing }: { pairing: RemotePairing }) {
  const intl = useIntl();
  const expiresAt = pairing.step === 'ready' ? pairing.expiresAt : null;
  const secondsLeft = useSecondsUntil(expiresAt);
  const [copied, setCopied] = useState(false);
  const isUsable = pairing.step === 'ready' && secondsLeft > 0;
  const isOver = pairing.step === 'failed' || (pairing.step === 'ready' && secondsLeft === 0);

  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    box.current?.scrollIntoView({ block: 'nearest' });
  }, [pairing.step]);

  return (
    <div ref={box} className="space-y-3 rounded-md border border-border-primary p-4 text-xs">
      {pairing.step === 'preparing' && <p>{intl.formatMessage(i18n.preparing)}</p>}
      {pairing.step === 'approving' && (
        <p>{intl.formatMessage(i18n.approving, { label: pairing.label })}</p>
      )}
      {pairing.step === 'failed' && (
        <Problem text={intl.formatMessage(i18n.pairingFailed, { message: pairing.message })} />
      )}
      {pairing.step === 'ready' && !isUsable && <p>{intl.formatMessage(i18n.expired)}</p>}
      {pairing.step === 'ready' && isUsable && (
        <>
          <p>{intl.formatMessage(i18n.scan)}</p>
          <img
            alt={intl.formatMessage(i18n.pictureLabel)}
            className="h-64 w-64 rounded-md bg-white"
            src={`data:image/svg+xml,${encodeURIComponent(pairing.picture)}`}
          />
          <p className="text-text-secondary">
            {intl.formatMessage(i18n.timeLeft, { seconds: secondsLeft })}
          </p>
          <p className="text-text-secondary">{intl.formatMessage(i18n.scanWarning)}</p>
        </>
      )}
      <div className="flex gap-2">
        {pairing.step === 'ready' && isUsable && (
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              void navigator.clipboard.writeText(pairing.code).then(() => setCopied(true));
            }}
          >
            {copied ? <Check /> : <Copy />}
            {intl.formatMessage(copied ? i18n.copied : i18n.copy)}
          </Button>
        )}
        {isOver && (
          <Button size="sm" onClick={() => void window.electron.pairPhone()}>
            {intl.formatMessage(i18n.newCode)}
          </Button>
        )}
        <Button variant="ghost" size="sm" onClick={() => void window.electron.cancelPairing()}>
          {intl.formatMessage(i18n.cancel)}
        </Button>
      </div>
    </div>
  );
}

function Problem({ text }: { text: string }) {
  return (
    <p role="alert" className="flex items-center gap-1 text-xs text-red-500">
      <AlertCircle size={12} />
      {text}
    </p>
  );
}

function useSecondsUntil(time: number | null): number {
  const [now, setNow] = useState(Date.now);

  useEffect(() => {
    if (time === null) {
      return;
    }
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [time]);

  return time === null ? 0 : Math.max(0, Math.ceil((time - now) / 1000));
}
