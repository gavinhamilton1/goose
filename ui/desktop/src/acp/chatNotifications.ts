import type {
  GooseSessionNotification_unstable,
  ProviderDeviceCodeNotification_unstable,
} from '@aaif/goose-acp-client';
import type { SessionNotification } from '@agentclientprotocol/sdk/unstable';
import { AppEvents } from '../constants/events';
import { maybeHandlePlatformEvent } from '../utils/platform_events';
import { toolNotificationEvent } from './adapter/toolNotifications';
import { isRecord } from './adapter/shared';
import { acpChatSessionController } from './chatSessionController';
import { acpChatSessionActions, acpChatSessionStore } from './chatSessionStore';
import {
  cancelAcpElicitationRequestsForSession,
  dismissAcpElicitationRequest,
} from './elicitationRequests';
import { publishLiveVoiceInteractionEnded } from './liveVoiceNotifications';
import {
  cancelAcpPermissionRequestsForSession,
  dismissAcpPermissionRequest,
} from './permissionRequests';

export function handleAcpSessionNotification(notification: SessionNotification): Promise<void> {
  if (handleOtherClientsChange(notification)) {
    return Promise.resolve();
  }

  const snapshot = acpChatSessionStore.getSnapshot(notification.sessionId);
  const sessionNameBeforeNotification = snapshot?.session?.name;
  const updatedName =
    notification.update.sessionUpdate === 'session_info_update'
      ? notification.update.title
      : undefined;
  // Renames arrive for every chat, and only those shown here need the rest.
  if (snapshot || !updatedName) {
    acpChatSessionActions.applyAcpSessionNotification(notification);
  }
  maybeHandleLivePlatformEvent(notification);

  if (updatedName && updatedName !== sessionNameBeforeNotification) {
    window.dispatchEvent(
      new CustomEvent(AppEvents.SESSION_RENAMED, {
        detail: { sessionId: notification.sessionId, newName: updatedName },
      })
    );
  }

  return Promise.resolve();
}

/** Handles what another window or a paired phone did, and returns whether that was all. */
function handleOtherClientsChange({ sessionId, update }: SessionNotification): boolean {
  if (update.sessionUpdate !== 'session_info_update' || !isRecord(update._meta?.goose)) {
    return false;
  }

  const { listChanged, historyChanged, replayStarted, answeredQuestion, activeRunId } =
    update._meta.goose;
  if (listChanged === true) {
    window.dispatchEvent(new CustomEvent(AppEvents.SESSION_LIST_CHANGED));
    return true;
  }
  if (historyChanged === true) {
    if (acpChatSessionStore.getSnapshot(sessionId)) {
      void acpChatSessionController.restoreSession(sessionId);
    }
    return true;
  }
  if (replayStarted === true) {
    acpChatSessionActions.restartSessionReplay(sessionId);
    return true;
  }
  if (typeof answeredQuestion === 'string') {
    dismissAcpPermissionRequest(sessionId, answeredQuestion);
    dismissAcpElicitationRequest(sessionId, answeredQuestion);
    return true;
  }
  if (
    activeRunId === null &&
    acpChatSessionStore.getSnapshot(sessionId)?.activePromptAttemptId == null
  ) {
    cancelAcpPermissionRequestsForSession(sessionId);
    cancelAcpElicitationRequestsForSession(sessionId);
  }
  return false;
}

function maybeHandleLivePlatformEvent(notification: SessionNotification): void {
  const update = notification.update;
  if (
    update.sessionUpdate !== 'tool_call_update' ||
    update.status === 'completed' ||
    update.status === 'failed'
  ) {
    return;
  }

  const event = toolNotificationEvent(update);
  if (event?.message.method === 'platform_event') {
    maybeHandlePlatformEvent(event.message, notification.sessionId);
  }
}

export function handleAcpGooseSessionNotification(
  notification: GooseSessionNotification_unstable
): Promise<void> {
  if (notification.update.sessionUpdate === 'live_voice_interaction_ended') {
    publishLiveVoiceInteractionEnded({
      sessionId: notification.sessionId,
      update: notification.update,
    });
    return Promise.resolve();
  }

  acpChatSessionActions.applyAcpGooseSessionNotification(notification);
  return Promise.resolve();
}

export function handleAcpProviderDeviceCodeNotification(
  notification: ProviderDeviceCodeNotification_unstable
): Promise<void> {
  window.dispatchEvent(new CustomEvent('goose:device-code', { detail: notification }));
  return Promise.resolve();
}
