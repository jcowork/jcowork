import { useEffect, useEffectEvent } from 'react';
import { WS_BASE } from '../config';

// Only an invalidation signal crosses the socket. Reload through the authenticated API.
export function useProjectUpdates(token: string, enabled: boolean, refresh: () => void) {
  const update = useEffectEvent(refresh);
  useEffect(() => {
    if (!enabled || !token) return;
    let stopped = false;
    let socket: WebSocket;
    let retry: number;
    const base = WS_BASE || (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host;
    function connect() {
      socket = new WebSocket(base + '/api/ws/projects?token=' + encodeURIComponent(token));
      socket.onopen = socket.onmessage = () => { if (!stopped) update(); };
      socket.onclose = () => { if (!stopped) retry = window.setTimeout(connect, 5000); };
    }
    connect();
    const reload = () => update();
    window.addEventListener('focus', reload);
    return () => {
      stopped = true;
      clearTimeout(retry);
      socket.close();
      window.removeEventListener('focus', reload);
    };
  }, [token, enabled]);
}
