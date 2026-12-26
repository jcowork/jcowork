import { useState, useEffect, useRef } from 'react';
import { useT, useLang } from '../i18n';
import ProviderManager from './ProviderManager';
import PhoneCodeFields from './PhoneCode';
import { mapAuthError } from '../authErrors';

interface ModelInfo {
  id: string;
  name: string;
  context_length: number;
}

interface ProviderInfo {
  id: string;
  name: string;
  models: ModelInfo[];
}

/** Shape of every `/api/profile` response. */
interface ProfileDto {
  username: string;
  phone_masked: string;
  phone_bound: boolean;
  email_masked?: string;
  email_bound?: boolean;
  is_admin: boolean;
}

/** Shape of the redacted `/api/admin/mail` response (no password, ever). */
interface MailConfigDto {
  provider: string;
  smtp_host: string;
  smtp_port: number;
  smtp_username: string;
  password_set: boolean;
  smtp_from: string;
  allow_register: boolean;
  resolved: 'smtp' | 'dev' | 'invalid';
  source: 'stored' | 'env';
}

/** Shape of the redacted `/api/admin/voice` response (no API key, ever). */
interface VoiceConfigDto {
  api_key_set: boolean;
  workspace_id: string;
  asr_model: string;
  tts_model: string;
  tts_voice: string;
  asr_url: string;
  tts_url: string;
  backend: 'cloud' | 'local';
  local_asr_url: string;
  local_tts_url: string;
  local_voice: string;
  hybrid: boolean;
  realtime_voice: string;
  hybrid_active: boolean;
  cloud_configured: boolean;
  enabled: boolean;
  source: 'stored' | 'env';
}

interface VoiceFormState {
  apiKey: string;
  workspaceId: string;
  asrModel: string;
  ttsModel: string;
  ttsVoice: string;
  backend: 'cloud' | 'local';
  localAsrUrl: string;
  localTtsUrl: string;
  localVoice: string;
  hybrid: boolean;
  realtimeVoice: string;
  asrUrl: string;
}

interface SettingsProps {
  onClose: () => void;
  userId: string;
  token: string;
}

/** Decode a recorded blob and resample to 16 kHz s16le base64 — the exact
 * format the sidecar's /embed (and thus the enrollment API) expects. */
async function blobTo16kB64(blob: Blob): Promise<string> {
  const ac = new AudioContext();
  let decoded: AudioBuffer;
  try {
    decoded = await ac.decodeAudioData(await blob.arrayBuffer());
  } finally {
    void ac.close();
  }
  const off = new OfflineAudioContext(1, Math.max(1, Math.ceil(decoded.duration * 16000)), 16000);
  const src = off.createBufferSource();
  src.buffer = decoded;
  src.connect(off.destination);
  src.start();
  const f32 = (await off.startRendering()).getChannelData(0);
  const i16 = new Int16Array(f32.length);
  for (let i = 0; i < f32.length; i++) {
    i16[i] = Math.max(-32768, Math.min(32767, Math.round(f32[i] * 32767)));
  }
  const bytes = new Uint8Array(i16.buffer);
  let bin = '';
  for (let i = 0; i < bytes.length; i += 8192) {
    bin += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return btoa(bin);
}

export default function Settings({ onClose, userId, token }: SettingsProps) {
  const t = useT();
  const { lang, setLang } = useLang();
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [selectedProvider, setSelectedProvider] = useState<string>('');
  const [selectedModel, setSelectedModel] = useState<string>('');
  const [loading, setLoading] = useState(true);
  const [agentIdentity, setAgentIdentity] = useState<string>('');
  const [identityLoading, setIdentityLoading] = useState(true);
  const [identitySaving, setIdentitySaving] = useState(false);
  const [identityStatus, setIdentityStatus] = useState<'idle' | 'saved' | 'error'>('idle');
  const [showProviderManager, setShowProviderManager] = useState(false);
  const [loadError, setLoadError] = useState('');

  // Admin mail-channel state (section renders for admins only)
  const [isAdmin, setIsAdmin] = useState(false);
  const [mailCfg, setMailCfg] = useState<MailConfigDto | null>(null);
  const [mailProvider, setMailProvider] = useState('auto');
  const [mailForm, setMailForm] = useState({ host: '', port: '465', username: '', password: '', from: '' });
  const [mailAllowRegister, setMailAllowRegister] = useState(true);
  const [mailLoading, setMailLoading] = useState(true);
  const [mailSaving, setMailSaving] = useState(false);
  const [mailStatus, setMailStatus] = useState<'idle' | 'saved' | 'tested' | 'error'>('idle');
  const [mailError, setMailError] = useState('');
  const [testEmail, setTestEmail] = useState('');
  const [testBusy, setTestBusy] = useState(false);

  // Admin voice-channel state (section renders for admins only)
  const [voiceCfg, setVoiceCfg] = useState<VoiceConfigDto | null>(null);
  const [voiceForm, setVoiceForm] = useState<VoiceFormState>({
    apiKey: '', workspaceId: '', asrModel: '', ttsModel: '', ttsVoice: '', backend: 'cloud',
    localAsrUrl: '', localTtsUrl: '', localVoice: '', hybrid: true, realtimeVoice: '', asrUrl: '',
  });
  const [voiceLoading, setVoiceLoading] = useState(true);
  const [voiceSaving, setVoiceSaving] = useState(false);
  const [voiceStatus, setVoiceStatus] = useState<'idle' | 'saved' | 'error'>('idle');
  const [voiceError, setVoiceError] = useState('');
  // Which voice card triggered the last save, so errors/status show in one place.
  const [voiceSection, setVoiceSection] = useState<'realtime' | 'service'>('realtime');

  // A4 voiceprint enrollment (all users; the gate applies to local ASR only)
  const [vpInfo, setVpInfo] = useState<{ enrolled: boolean; created_at?: string } | null>(null);
  const [vpRec, setVpRec] = useState<{ index: number; left: number } | null>(null);
  const [vpBusy, setVpBusy] = useState(false);
  const [vpError, setVpError] = useState('');
  const [vpNotice, setVpNotice] = useState('');
  const vpCancelRef = useRef(false);

  // Account profile (display name + bound phone number / email)
  const [profileName, setProfileName] = useState('');
  const [phoneMasked, setPhoneMasked] = useState('');
  const [phoneBound, setPhoneBound] = useState(false);
  const [emailMasked, setEmailMasked] = useState('');
  const [emailBound, setEmailBound] = useState(false);
  const [profileLoading, setProfileLoading] = useState(true);
  const [profileError, setProfileError] = useState('');
  const [profileNotice, setProfileNotice] = useState('');
  const [nameSaving, setNameSaving] = useState(false);
  const [changingPhone, setChangingPhone] = useState(false);
  const [phoneForm, setPhoneForm] = useState({ phone: '', code: '' });
  const [phoneSaving, setPhoneSaving] = useState(false);
  const [phoneSending, setPhoneSending] = useState(false);
  const [phoneCountdown, setPhoneCountdown] = useState(0);

  const MODEL_KEY = `jcowork_model_${userId}`;

  // Save the selection locally (instant UI) and server-side so backend-started
  // conversations — the Feishu bot — use the same model.
  const saveModel = (provider: string, model: string) => {
    localStorage.setItem(MODEL_KEY, JSON.stringify({ provider, model }));
    if (!model) return;
    void fetch('/api/settings/model', {
      method: 'PUT',
      headers: {
        'Authorization': `Bearer ${token}`,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ model: `${provider}:${model}` }),
    }).catch(() => {});
  };

  useEffect(() => {
    fetch('/api/agent-identity', {
      headers: { 'Authorization': `Bearer ${token}` },
    })
      .then(r => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json();
      })
      .then((data: { identity: string }) => {
        setAgentIdentity(data.identity || '');
        setIdentityLoading(false);
      })
      .catch(() => setIdentityLoading(false));
  }, []);

  const saveAgentIdentity = () => {
    setIdentitySaving(true);
    setIdentityStatus('idle');
    fetch('/api/agent-identity', {
      method: 'PUT',
      headers: {
        'Authorization': `Bearer ${token}`,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ identity: agentIdentity }),
    })
      .then(r => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json();
      })
      .then(() => {
        setIdentityStatus('saved');
        setTimeout(() => setIdentityStatus('idle'), 2000);
      })
      .catch(() => setIdentityStatus('error'))
      .finally(() => setIdentitySaving(false));
  };

  // --- Account profile ---

  const applyProfile = (data: ProfileDto) => {
    setProfileName(data.username || '');
    setPhoneMasked(data.phone_masked || '');
    setPhoneBound(!!data.phone_bound);
    setEmailMasked(data.email_masked || '');
    setEmailBound(!!data.email_bound);
    setIsAdmin(!!data.is_admin);
  };

  // --- Admin mail channel ---

  const applyMailConfig = (data: MailConfigDto) => {
    setMailCfg(data);
    setMailProvider(data.provider || 'auto');
    // Never echo the password back into the form; empty means "keep".
    setMailForm(f => ({ ...f, password: '' }));
    setMailAllowRegister(!!data.allow_register);
  };

  const saveMailConfig = async () => {
    setMailSaving(true);
    setMailStatus('idle');
    setMailError('');
    try {
      const res = await fetch('/api/admin/mail', {
        method: 'PUT',
        headers: { 'Authorization': `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({
          provider: mailProvider,
          smtp_host: mailForm.host.trim(),
          smtp_port: Number(mailForm.port) || 465,
          smtp_username: mailForm.username.trim(),
          smtp_password: mailForm.password,
          smtp_from: mailForm.from.trim(),
          allow_register: mailAllowRegister,
        }),
      });
      const data = await res.json().catch(() => null);
      if (res.ok && data) {
        applyMailConfig(data);
        setMailStatus('saved');
        setTimeout(() => setMailStatus('idle'), 2000);
      } else {
        setMailError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setMailError(t('networkError'));
    }
    setMailSaving(false);
  };

  const clearStoredMailConfig = async () => {
    setMailSaving(true);
    setMailStatus('idle');
    setMailError('');
    try {
      const res = await fetch('/api/admin/mail', {
        method: 'DELETE',
        headers: { 'Authorization': `Bearer ${token}` },
      });
      const data = await res.json().catch(() => null);
      if (res.ok && data) {
        applyMailConfig(data);
        setMailForm(f => ({
          ...f,
          host: data.smtp_host || '',
          port: String(data.smtp_port || 465),
          username: data.smtp_username || '',
          from: data.smtp_from || '',
        }));
        setMailStatus('saved');
        setTimeout(() => setMailStatus('idle'), 2000);
      } else {
        setMailError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setMailError(t('networkError'));
    }
    setMailSaving(false);
  };

  const sendTestMail = async () => {
    setMailError('');
    setMailStatus('idle');
    if (!testEmail.trim()) {
      setMailError(t('invalidEmail'));
      return;
    }
    setTestBusy(true);
    try {
      const res = await fetch('/api/admin/mail/test', {
        method: 'POST',
        headers: { 'Authorization': `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({ to: testEmail.trim() }),
      });
      const data = await res.json().catch(() => null);
      if (res.ok) {
        setMailStatus('tested');
        setTimeout(() => setMailStatus('idle'), 2500);
      } else {
        setMailError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setMailError(t('networkError'));
    }
    setTestBusy(false);
  };

  // --- Admin voice channel ---

  // Mirrors `VoiceConfig::default_asr_url` on the server; an empty workspace
  // means the endpoint cannot be derived yet.
  const defaultRealtimeUrl = (workspaceId: string, asrModel: string) => {
    const ws = workspaceId.trim();
    if (!ws) return '';
    const model = asrModel.trim() || voiceCfg?.asr_model || 'qwen3.8-omni-flash-realtime';
    return `wss://${ws}.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime?model=${model}`;
  };

  const applyVoiceConfig = (data: VoiceConfigDto) => {
    setVoiceCfg(data);
    // Never echo the API key back into the form; empty means "keep".
    setVoiceForm({
      apiKey: '',
      workspaceId: data.workspace_id || '',
      asrModel: data.asr_model || '',
      ttsModel: data.tts_model || '',
      ttsVoice: data.tts_voice || '',
      backend: data.backend || 'cloud',
      localAsrUrl: data.local_asr_url || '',
      localTtsUrl: data.local_tts_url || '',
      localVoice: data.local_voice || '',
      hybrid: data.hybrid !== false,
      realtimeVoice: data.realtime_voice || 'Tina',
      asrUrl: data.asr_url || '',
    });
  };

  // Editing the workspace or model refreshes the endpoint field while it still
  // holds the auto-derived URL; a manually overridden URL is preserved.
  const updateRealtimeTarget = (changes: { workspaceId?: string; asrModel?: string }) => {
    const next = { ...voiceForm, ...changes };
    const prevDerived = defaultRealtimeUrl(voiceForm.workspaceId, voiceForm.asrModel);
    const current = voiceForm.asrUrl.trim();
    if (!current || current === prevDerived) {
      next.asrUrl = defaultRealtimeUrl(next.workspaceId, next.asrModel);
    }
    setVoiceForm(next);
    setVoiceError('');
  };

  const saveVoiceConfig = async (section: 'realtime' | 'service' = 'service') => {
    setVoiceSection(section);
    setVoiceSaving(true);
    setVoiceStatus('idle');
    setVoiceError('');
    const derivedUrl = defaultRealtimeUrl(voiceForm.workspaceId, voiceForm.asrModel);
    const endpoint = voiceForm.asrUrl.trim();
    // Empty or auto-derived endpoints are left to the server so changing the
    // workspace/model keeps re-deriving the workspace-bound realtime URL.
    const asrUrl = !endpoint || endpoint === derivedUrl ? '' : endpoint;
    try {
      const res = await fetch('/api/admin/voice', {
        method: 'PUT',
        headers: { 'Authorization': `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({
          api_key: voiceForm.apiKey,
          workspace_id: voiceForm.workspaceId.trim(),
          asr_model: voiceForm.asrModel.trim(),
          tts_model: voiceForm.ttsModel.trim(),
          tts_voice: voiceForm.ttsVoice.trim(),
          backend: voiceForm.backend,
          local_asr_url: voiceForm.localAsrUrl.trim(),
          local_tts_url: voiceForm.localTtsUrl.trim(),
          local_voice: voiceForm.localVoice.trim(),
          hybrid: voiceForm.hybrid,
          realtime_voice: voiceForm.realtimeVoice.trim(),
          asr_url: asrUrl,
        }),
      });
      const data = await res.json().catch(() => null);
      if (res.ok && data) {
        applyVoiceConfig(data);
        setVoiceStatus('saved');
        setTimeout(() => setVoiceStatus('idle'), 2000);
      } else {
        setVoiceError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setVoiceError(t('networkError'));
    }
    setVoiceSaving(false);
  };

  const clearStoredVoiceConfig = async () => {
    setVoiceSection('service');
    setVoiceSaving(true);
    setVoiceStatus('idle');
    setVoiceError('');
    try {
      const res = await fetch('/api/admin/voice', {
        method: 'DELETE',
        headers: { 'Authorization': `Bearer ${token}` },
      });
      const data = await res.json().catch(() => null);
      if (res.ok && data) {
        applyVoiceConfig(data);
        setVoiceStatus('saved');
        setTimeout(() => setVoiceStatus('idle'), 2000);
      } else {
        setVoiceError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setVoiceError(t('networkError'));
    }
    setVoiceSaving(false);
  };

  useEffect(() => {
    fetch('/api/profile', { headers: { 'Authorization': `Bearer ${token}` } })
      .then(r => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json();
      })
      .then((data: ProfileDto) => {
        applyProfile(data);
        setProfileLoading(false);
      })
      .catch(() => setProfileLoading(false));
  }, []);

  // Load the live mail channel configuration (admin only). The password field
  // always starts empty: the server never echoes it, and an empty submit
  // keeps the stored one. `mailLoading` starts true so the section shows its
  // loading state as soon as the admin flag arrives.
  useEffect(() => {
    if (!isAdmin) return;
    fetch('/api/admin/mail', { headers: { 'Authorization': `Bearer ${token}` } })
      .then(r => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json();
      })
      .then((data: MailConfigDto) => {
        applyMailConfig(data);
        setMailForm(f => ({
          ...f,
          host: data.smtp_host || '',
          port: String(data.smtp_port || 465),
          username: data.smtp_username || '',
          from: data.smtp_from || '',
        }));
        setMailLoading(false);
      })
      .catch(() => setMailLoading(false));
  }, [isAdmin, token]);

  // Load the live voice channel configuration (admin only). Same contract as
  // mail: the key field starts empty and an empty submit keeps the stored one.
  useEffect(() => {
    if (!isAdmin) return;
    fetch('/api/admin/voice', { headers: { 'Authorization': `Bearer ${token}` } })
      .then(r => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json();
      })
      .then((data: VoiceConfigDto) => {
        applyVoiceConfig(data);
        setVoiceLoading(false);
      })
      .catch(() => setVoiceLoading(false));
  }, [isAdmin, token]);

  // Voiceprint enrollment status (every user). A failed load simply leaves
  // the card in its neutral state — enrollment is optional.
  useEffect(() => {
    fetch('/api/voice/voiceprint', { headers: { 'Authorization': `Bearer ${token}` } })
      .then(r => (r.ok ? r.json() : null))
      .then(d => { if (d) setVpInfo(d); })
      .catch(() => {});
  }, [token]);

  // Auto-dismiss the voiceprint success banner.
  useEffect(() => {
    if (!vpNotice) return;
    const handle = setTimeout(() => setVpNotice(''), 3000);
    return () => clearTimeout(handle);
  }, [vpNotice]);

  // Auto-dismiss the success banner
  useEffect(() => {
    if (!profileNotice) return;
    const handle = setTimeout(() => setProfileNotice(''), 2500);
    return () => clearTimeout(handle);
  }, [profileNotice]);

  // Resend cooldown. The server enforces it too; this only keeps the button
  // from looking broken while it refuses to send.
  useEffect(() => {
    if (phoneCountdown <= 0) return;
    const handle = setTimeout(() => setPhoneCountdown(c => c - 1), 1000);
    return () => clearTimeout(handle);
  }, [phoneCountdown]);

  // Record 3 × ~5 s samples (same capture constraints as the call channel),
  // resample each to 16 kHz PCM and enroll them in one POST. Cancel stops
  // between samples and releases the mic without uploading anything.
  const enrollVoiceprint = async () => {
    setVpError('');
    setVpNotice('');
    vpCancelRef.current = false;
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
      });
    } catch {
      setVpError(t('vpMicDenied'));
      return;
    }
    const blobs: Blob[] = [];
    try {
      for (let i = 0; i < 3; i++) {
        if (vpCancelRef.current) break;
        setVpRec({ index: i, left: 5 });
        const rec = new MediaRecorder(stream);
        const chunks: Blob[] = [];
        rec.ondataavailable = e => { if (e.data.size) chunks.push(e.data); };
        const stopped = new Promise<void>(res => { rec.onstop = () => res(); });
        rec.start();
        for (let s = 5; s > 0; s--) {
          await new Promise(r => setTimeout(r, 1000));
          if (vpCancelRef.current) break;
          setVpRec({ index: i, left: s - 1 });
        }
        rec.stop();
        await stopped;
        if (vpCancelRef.current) break;
        blobs.push(new Blob(chunks, { type: rec.mimeType || 'audio/webm' }));
      }
    } finally {
      stream.getTracks().forEach(tr => tr.stop());
      setVpRec(null);
    }
    if (vpCancelRef.current || blobs.length < 3) return;
    setVpBusy(true);
    try {
      const samples = await Promise.all(blobs.map(blobTo16kB64));
      const res = await fetch('/api/voice/voiceprint', {
        method: 'POST',
        headers: { 'Authorization': `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({ samples }),
      });
      const data = await res.json().catch(() => null);
      if (res.ok && data?.enrolled) {
        setVpInfo(data);
        setVpNotice(t('vpEnrollOk'));
      } else {
        setVpError(data?.error ? `${t('vpFailed')}: ${data.error}` : t('vpFailed'));
      }
    } catch {
      setVpError(t('vpFailed'));
    }
    setVpBusy(false);
  };

  const deleteVoiceprint = async () => {
    if (!window.confirm(t('vpConfirmDelete'))) return;
    setVpError('');
    setVpNotice('');
    setVpBusy(true);
    try {
      const res = await fetch('/api/voice/voiceprint', {
        method: 'DELETE',
        headers: { 'Authorization': `Bearer ${token}` },
      });
      if (res.ok) {
        setVpInfo({ enrolled: false });
        setVpNotice(t('vpDeleteOk'));
      } else {
        setVpError(t('vpFailed'));
      }
    } catch {
      setVpError(t('networkError'));
    }
    setVpBusy(false);
  };

  const saveDisplayName = async () => {
    setProfileError('');
    setProfileNotice('');
    setNameSaving(true);
    try {
      const res = await fetch('/api/profile/username', {
        method: 'PUT',
        headers: { 'Authorization': `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({ username: profileName.trim() }),
      });
      const data = await res.json().catch(() => null);
      if (res.ok && data) {
        applyProfile(data);
        setProfileNotice(t('nameUpdated'));
      } else {
        setProfileError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setProfileError(t('networkError'));
    }
    setNameSaving(false);
  };

  const sendPhoneCode = async () => {
    setProfileError('');
    if (!phoneForm.phone.trim()) {
      setProfileError(t('invalidPhone'));
      return;
    }
    setPhoneSending(true);
    try {
      const res = await fetch('/api/auth/sms/send', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ phone: phoneForm.phone.trim() }),
      });
      const data = await res.json().catch(() => null);
      if (res.ok) {
        // Let the server pick the cooldown so the disabled button stays in
        // step with the throttle that will actually reject the next request.
        setPhoneCountdown(Number(data?.resend_after) || 60);
      } else {
        setProfileError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setProfileError(t('networkError'));
    }
    setPhoneSending(false);
  };

  const savePhone = async () => {
    setProfileError('');
    setProfileNotice('');
    setPhoneSaving(true);
    try {
      const res = await fetch('/api/profile/phone', {
        method: 'POST',
        headers: { 'Authorization': `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({ phone: phoneForm.phone.trim(), code: phoneForm.code.trim() }),
      });
      const data = await res.json().catch(() => null);
      if (res.ok && data) {
        applyProfile(data);
        setChangingPhone(false);
        setPhoneForm({ phone: '', code: '' });
        setProfileNotice(t('phoneUpdated'));
      } else {
        setProfileError(mapAuthError(t, data?.error || '', data || undefined));
      }
    } catch {
      setProfileError(t('networkError'));
    }
    setPhoneSaving(false);
  };

  useEffect(() => {
    const authHeaders = { 'Authorization': `Bearer ${token}` };
    Promise.all([
      fetch('/api/providers', { headers: authHeaders }).then(r => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json() as Promise<{ providers: ProviderInfo[]; default_model: string }>;
      }),
      // The server-side copy is what backend conversations (the Feishu bot) use.
      fetch('/api/settings', { headers: authHeaders })
        .then(r => (r.ok ? r.json() as Promise<{ model: string | null }> : null))
        .catch(() => null),
    ])
      .then(([data, settings]) => {
        const providers = data.providers;
        const serverDefault = data.default_model || ''; // e.g. "moonshot:kimi-k2.6"
        const serverModel = settings?.model || '';
        setProviders(providers);
        setLoading(false);
        // Auto-select: localStorage, then the saved server-side choice, then the
        // server default. Keeping the server in sync matters because the Feishu
        // bot runs agent turns without a browser.
        const saved = localStorage.getItem(MODEL_KEY);
        let initialProvider = '';
        let initialModel = '';
        if (saved) {
          try {
            const parsed = JSON.parse(saved);
            initialProvider = parsed.provider || '';
            initialModel = parsed.model || '';
          } catch {}
        }
        if (!initialProvider && serverModel.includes(':')) {
          const colonIdx = serverModel.indexOf(':');
          initialProvider = serverModel.slice(0, colonIdx);
          initialModel = serverModel.slice(colonIdx + 1);
        }
        // If no saved preference, use server default
        if (!initialProvider && serverDefault.includes(':')) {
          const colonIdx = serverDefault.indexOf(':');
          initialProvider = serverDefault.slice(0, colonIdx);
          initialModel = serverDefault.slice(colonIdx + 1);
        }
        // Validate saved/default values exist in providers
        const validProvider = providers.find(p => p.id === initialProvider);
        if (validProvider) {
          setSelectedProvider(initialProvider);
          const validModel = validProvider.models.find(m => m.id === initialModel);
          if (validModel) {
            setSelectedModel(initialModel);
            // Keep the server copy current: the Feishu bot runs turns without
            // this page, and older browsers only saved the choice locally.
            saveModel(initialProvider, initialModel);
          } else if (validProvider.models.length > 0) {
            setSelectedModel(validProvider.models[0].id);
            saveModel(initialProvider, validProvider.models[0].id);
          }
        } else if (providers.length > 0) {
          setSelectedProvider(providers[0].id);
          if (providers[0].models.length > 0) {
            setSelectedModel(providers[0].models[0].id);
            saveModel(providers[0].id, providers[0].models[0].id);
          }
        }
      })
      .catch(() => {
        setLoading(false);
        setLoadError('Failed to load settings. Please try refreshing the page.');
      });
  }, []);

  const currentProvider = providers.find(p => p.id === selectedProvider);
  const currentModel = currentProvider?.models.find(m => m.id === selectedModel);

  const handleProviderChange = (providerId: string) => {
    setSelectedProvider(providerId);
    const provider = providers.find(p => p.id === providerId);
    if (provider && provider.models.length > 0) {
      const model = provider.models[0].id;
      setSelectedModel(model);
      saveModel(providerId, model);
    } else {
      setSelectedModel('');
      saveModel(providerId, '');
    }
  };

  const formatContext = (len: number) => {
    if (len >= 1_000_000) return `${len / 1_000_000}M`;
    if (len >= 1000) return `${len / 1000}K`;
    return `${len}`;
  };

  const selectStyle: React.CSSProperties = {
    width: '100%',
    padding: '10px 12px',
    borderRadius: 8,
    border: '1px solid #444',
    background: '#1a1a1a',
    color: '#eee',
    fontSize: 14,
    outline: 'none',
    cursor: 'pointer',
    appearance: 'none',
    backgroundImage: 'url("data:image/svg+xml,%3Csvg xmlns=\'http://www.w3.org/2000/svg\' width=\'12\' height=\'12\' fill=\'%23888\' viewBox=\'0 0 16 16\'%3E%3Cpath d=\'M8 11L3 6h10z\'/%3E%3C/svg%3E")',
    backgroundRepeat: 'no-repeat',
    backgroundPosition: 'right 12px center',
  };

  const cardStyle: React.CSSProperties = {
    background: '#1a1a1a',
    borderRadius: 12,
    padding: 20,
    border: '1px solid #2a2a2a',
  };

  const labelStyle: React.CSSProperties = {
    display: 'block',
    color: '#888',
    fontSize: 12,
    marginBottom: 8,
    fontWeight: 500,
    textTransform: 'uppercase' as const,
    letterSpacing: '0.5px',
  };

  const tagStyle: React.CSSProperties = {
    display: 'inline-block',
    padding: '2px 8px',
    borderRadius: 4,
    fontSize: 11,
    marginLeft: 8,
    verticalAlign: 'middle',
  };

  const fieldStyle: React.CSSProperties = {
    width: '100%', padding: '10px 12px', borderRadius: 8,
    border: '1px solid #444', background: '#1a1a1a', color: '#eee',
    fontSize: 13, outline: 'none', boxSizing: 'border-box',
  };

  const noticeStyle: React.CSSProperties = {
    padding: '8px 12px', marginBottom: 12, borderRadius: 6,
    background: '#1f2a3a', border: '1px solid #1f6feb55', color: '#8ab4f8',
    fontSize: 12, lineHeight: 1.5,
  };

  return (
    <div style={{ padding: 24, maxWidth: 600, margin: '0 auto' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 28 }}>
        <h2 style={{ fontSize: 22, fontWeight: 600 }}>{t('settings')}</h2>
        <button
          onClick={onClose}
          style={{
            padding: '8px 18px', borderRadius: 8, border: '1px solid #444',
            background: 'transparent', color: '#ccc', cursor: 'pointer', fontSize: 14,
          }}
        >
          {t('backToChat')}
        </button>
      </div>

      {loadError && (
        <div style={{
          padding: '12px 16px', marginBottom: 16, borderRadius: 8,
          background: '#3b1111', border: '1px solid #f87171', color: '#fca5a5', fontSize: 14,
        }}>
          ⚠️ {loadError}
        </div>
      )}

      {/* Account Profile Section */}
      <div style={{ ...cardStyle, marginBottom: 16 }}>
        <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8 }}>
          <span style={{ fontSize: 20 }}>🪪</span> {t('accountProfile')}
          {phoneBound && (
            <span style={{ ...tagStyle, background: '#23863622', color: '#3fb950' }}>{t('phoneBoundBadge')}</span>
          )}
        </h3>
        <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6, marginBottom: 12 }}>
          {t('accountProfileDesc')}
        </div>
        {profileError && (
          <div style={{
            padding: '8px 12px', marginBottom: 12, borderRadius: 6,
            background: '#3a1f1f', border: '1px solid #e5393555', color: '#e57373', fontSize: 12,
            display: 'flex', alignItems: 'center', gap: 8,
          }}>
            <span style={{ flex: 1 }}>{profileError}</span>
            <button onClick={() => setProfileError('')} style={{ background: 'none', border: 'none', color: '#e57373', cursor: 'pointer', fontSize: 13 }}>✕</button>
          </div>
        )}
        {profileLoading ? (
          <div style={{ color: '#888', fontSize: 13 }}>{t('loading')}</div>
        ) : (
          <>
            <div style={{ marginBottom: 16 }}>
              <label style={labelStyle}>{t('displayName')}</label>
              <div style={{ display: 'flex', gap: 8 }}>
                <input
                  value={profileName}
                  onChange={e => { setProfileName(e.target.value); setProfileError(''); }}
                  maxLength={24}
                  style={{
                    flex: 1, padding: '10px 12px', borderRadius: 8,
                    border: '1px solid #444', background: '#1a1a1a', color: '#eee',
                    fontSize: 13, outline: 'none', boxSizing: 'border-box',
                  }}
                />
                <button
                  onClick={saveDisplayName}
                  disabled={nameSaving || !profileName.trim()}
                  style={{
                    padding: '8px 20px', borderRadius: 8, border: 'none', flexShrink: 0,
                    background: (nameSaving || !profileName.trim()) ? '#333' : '#1f6feb',
                    color: '#fff', cursor: (nameSaving || !profileName.trim()) ? 'not-allowed' : 'pointer',
                    fontSize: 13, fontWeight: 500,
                  }}
                >
                  {nameSaving ? t('saving') : t('saveDisplayName')}
                </button>
              </div>
              <div style={{ color: '#666', fontSize: 12, marginTop: 6 }}>{t('displayNameHint')}</div>
            </div>

            {emailBound && (
              <div style={{ marginBottom: 16 }}>
                <label style={labelStyle}>{t('boundEmail')}</label>
                <span style={{ fontSize: 14, color: '#e6edf3' }}>{emailMasked}</span>
              </div>
            )}

            <div>
              <label style={labelStyle}>{t('boundPhone')}</label>
              {phoneBound && !changingPhone ? (
                <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
                  <span style={{ fontSize: 15, letterSpacing: 1, color: '#e6edf3' }}>{phoneMasked}</span>
                  <button
                    onClick={() => { setChangingPhone(true); setProfileError(''); setProfileNotice(''); }}
                    style={{
                      padding: '6px 14px', borderRadius: 8, border: '1px solid #1f6feb',
                      background: 'transparent', color: '#58a6ff', cursor: 'pointer', fontSize: 13,
                    }}
                  >
                    {t('changePhone')}
                  </button>
                </div>
              ) : (
                <form onSubmit={e => { e.preventDefault(); savePhone(); }}>
                  {changingPhone && (
                    <div style={{ color: '#888', fontSize: 12, lineHeight: 1.5, marginBottom: 10 }}>
                      {t('changePhoneHint')}
                    </div>
                  )}
                  <PhoneCodeFields
                    phone={phoneForm.phone}
                    code={phoneForm.code}
                    onPhoneChange={v => { setPhoneForm({ ...phoneForm, phone: v }); setProfileError(''); }}
                    onCodeChange={v => { setPhoneForm({ ...phoneForm, code: v }); setProfileError(''); }}
                    onSendCode={sendPhoneCode}
                    countdown={phoneCountdown}
                    sending={phoneSending}
                    autoFocus={false}
                  />
                  <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
                    <button
                      type="submit"
                      disabled={phoneSaving || !phoneForm.phone.trim() || !phoneForm.code.trim()}
                      style={{
                        padding: '8px 20px', borderRadius: 8, border: 'none',
                        background: (phoneSaving || !phoneForm.phone.trim() || !phoneForm.code.trim()) ? '#333' : '#1f6feb',
                        color: '#fff',
                        cursor: (phoneSaving || !phoneForm.phone.trim() || !phoneForm.code.trim()) ? 'not-allowed' : 'pointer',
                        fontSize: 13, fontWeight: 500,
                      }}
                    >
                      {phoneSaving ? t('saving') : t('save')}
                    </button>
                    {changingPhone && phoneBound && (
                      <button
                        type="button"
                        onClick={() => { setChangingPhone(false); setPhoneForm({ phone: '', code: '' }); setProfileError(''); }}
                        style={{
                          padding: '8px 16px', borderRadius: 8, border: '1px solid #444',
                          background: 'transparent', color: '#888', cursor: 'pointer', fontSize: 13,
                        }}
                      >
                        {t('cancel')}
                      </button>
                    )}
                  </div>
                </form>
              )}
            </div>
            {profileNotice && (
              <div style={{ color: '#3fb950', fontSize: 13, marginTop: 12 }}>{profileNotice}</div>
            )}
          </>
        )}
      </div>

      {/* LLM Provider Section */}
      <div style={cardStyle}>
        <h3 style={{ fontSize: 16, marginBottom: 16, display: 'flex', alignItems: 'center', gap: 8 }}>
          <span style={{ fontSize: 20 }}>🤖</span> LLM Provider
        </h3>

        {loading ? (
          <div style={{ color: '#888', textAlign: 'center', padding: 20 }}>{t('loadingProviders')}</div>
        ) : providers.length === 0 ? (
          <div style={{ color: '#f87171', textAlign: 'center', padding: 20 }}>
            当前账号尚未配置模型，请添加自己的 API Key。
            <button className="tech-btn" style={{marginLeft: 10, padding: '7px 12px'}} onClick={() => setShowProviderManager(true)}>{t('manageProviders')}</button>
          </div>
        ) : (
          <>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 20 }}>
              <div style={{ flex: 1 }}>
                <label style={labelStyle}>{t('provider')}</label>
                <select
                  value={selectedProvider}
                  onChange={e => handleProviderChange(e.target.value)}
                  style={selectStyle}
                >
                  {providers.map(p => (
                    <option key={p.id} value={p.id}>{p.name}</option>
                  ))}
                </select>
                <div style={{ color: '#666', fontSize: 12, marginTop: 4 }}>
                  {providers.length} provider{providers.length !== 1 ? 's' : ''} available
                </div>
              </div>
              <button
                onClick={() => setShowProviderManager(true)}
                style={{
                  padding: '8px 14px',
                  borderRadius: 8,
                  border: '1px solid #1f6feb',
                  background: 'transparent',
                  color: '#58a6ff',
                  cursor: 'pointer',
                  fontSize: 13,
                  fontWeight: 500,
                  marginLeft: 12,
                  whiteSpace: 'nowrap',
                  alignSelf: 'flex-end',
                }}
              >
                ⚙ {t('manageProviders')}
              </button>
            </div>

            {/* Model Select */}
            {currentProvider && currentProvider.models.length > 0 && (
              <div style={{ marginBottom: 16 }}>
                <label style={labelStyle}>{t('model')}</label>
                <select
                  value={selectedModel}
                  onChange={e => { setSelectedModel(e.target.value); saveModel(selectedProvider, e.target.value); }}
                  style={selectStyle}
                >
                  {currentProvider.models.map(m => (
                    <option key={m.id} value={m.id}>
                      {m.name} ({formatContext(m.context_length)} context)
                    </option>
                  ))}
                </select>
              </div>
            )}

            {/* Current Selection Summary */}
            {currentProvider && currentModel && (
              <div style={{
                marginTop: 16,
                padding: '12px 16px',
                borderRadius: 8,
                background: '#0d1117',
                border: '1px solid #30363d',
              }}>
                <div style={{ fontSize: 13, color: '#888', marginBottom: 4 }}>{t('activeSelection')}</div>
                <div style={{ fontSize: 15, fontWeight: 500 }}>
                  {currentProvider.name}
                  <span style={{ ...tagStyle, background: '#1f6feb22', color: '#58a6ff' }}>
                    {currentModel.name}
                  </span>
                  <span style={{ ...tagStyle, background: '#23863622', color: '#3fb950' }}>
                    {formatContext(currentModel.context_length)} ctx
                  </span>
                </div>
                <div style={{ fontSize: 12, color: '#666', marginTop: 4 }}>
                  Model ID: <code style={{ color: '#c9d1d9', background: '#161b22', padding: '2px 6px', borderRadius: 4 }}>
                    {selectedProvider}:{selectedModel}
                  </code>
                </div>
              </div>
            )}
          </>
        )}
      </div>

      {/* Provider Manager Modal */}
      {showProviderManager && (
        <ProviderManager
          token={token}
          onClose={() => setShowProviderManager(false)}
          onSaved={() => {
            // Refresh providers list
            fetch('/api/providers', {
              headers: { 'Authorization': `Bearer ${token}` },
            })
              .then(r => r.json())
              .then((data: { providers: ProviderInfo[]; default_model: string }) => {
                const rows = data.providers || [];
                setProviders(rows);
                const provider = rows.find(x => x.id === selectedProvider) ?? rows[0];
                const model = provider?.models.find(m => provider.id === selectedProvider && m.id === selectedModel)
                  ?? provider?.models.find(m => provider.id + ':' + m.id === data.default_model) ?? provider?.models[0];
                setSelectedProvider(provider?.id || '');
                setSelectedModel(model?.id || '');
                if (provider && model) saveModel(provider.id, model.id);
                else localStorage.removeItem(MODEL_KEY);
              })
              .catch(() => {});
          }}
        />
      )}

      {/* Agent Identity Section */}
      <div style={{ ...cardStyle, marginTop: 16 }}>
        <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8 }}>
          <span style={{ fontSize: 20 }}>🪪</span> {t('agentIdentity')}
        </h3>
        <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6, marginBottom: 12 }}>
          {t('agentIdentityDesc')}
        </div>
        {identityLoading ? (
          <div style={{ color: '#888', fontSize: 13 }}>{t('loading')}</div>
        ) : (
          <>
            <textarea
              value={agentIdentity}
              onChange={e => setAgentIdentity(e.target.value)}
              placeholder={t('identityPlaceholder')}
              rows={5}
              style={{
                width: '100%',
                padding: '10px 12px',
                borderRadius: 8,
                border: '1px solid #444',
                background: '#1a1a1a',
                color: '#eee',
                fontSize: 13,
                outline: 'none',
                resize: 'vertical',
                fontFamily: 'inherit',
                lineHeight: 1.6,
                boxSizing: 'border-box',
              }}
            />
            <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginTop: 10 }}>
              <button
                onClick={saveAgentIdentity}
                disabled={identitySaving}
                style={{
                  padding: '8px 20px',
                  borderRadius: 8,
                  border: 'none',
                  background: identitySaving ? '#333' : '#1f6feb',
                  color: '#fff',
                  cursor: identitySaving ? 'not-allowed' : 'pointer',
                  fontSize: 14,
                  fontWeight: 500,
                }}
              >
                {identitySaving ? t('saving') : t('saveIdentity')}
              </button>
              {agentIdentity && (
                <button
                  onClick={() => setAgentIdentity('')}
                  style={{
                    padding: '8px 16px',
                    borderRadius: 8,
                    border: '1px solid #444',
                    background: 'transparent',
                    color: '#888',
                    cursor: 'pointer',
                    fontSize: 14,
                  }}
                >
                  {t('resetDefault')}
                </button>
              )}
              {identityStatus === 'saved' && (
                <span style={{ color: '#3fb950', fontSize: 13 }}>{t('saved')}</span>
              )}
              {identityStatus === 'error' && (
                <span style={{ color: '#f87171', fontSize: 13 }}>{t('failedToSave')}</span>
              )}
            </div>
          </>
        )}
      </div>

      {/* Mail Channel Section (admin only) */}
      {isAdmin && (
        <div style={{ ...cardStyle, marginTop: 16 }}>
          <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <span style={{ fontSize: 20 }}>✉️</span> {t('mailSettingsSection')}
            {mailCfg && (
              <span style={{ ...tagStyle, background: mailCfg.resolved === 'smtp' ? '#23863622' : '#f0883e22', color: mailCfg.resolved === 'smtp' ? '#3fb950' : '#f0883e' }}>
                {mailCfg.resolved === 'smtp' ? t('mailResolvedSmtp') : t('mailResolvedDev')}
              </span>
            )}
            {mailCfg && (
              <span style={{ ...tagStyle, background: '#1f6feb22', color: '#58a6ff' }}>
                {mailCfg.source === 'stored' ? t('mailSourceStored') : t('mailSourceEnv')}
              </span>
            )}
          </h3>
          <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6, marginBottom: 12 }}>
            {t('mailSettingsDesc')}
          </div>
          {mailLoading ? (
            <div style={{ color: '#888', fontSize: 13 }}>{t('loading')}</div>
          ) : (
            <>
              {mailError && (
                <div style={{
                  padding: '8px 12px', marginBottom: 12, borderRadius: 6,
                  background: '#3a1f1f', border: '1px solid #e5393555', color: '#e57373', fontSize: 12,
                  display: 'flex', alignItems: 'center', gap: 8,
                }}>
                  <span style={{ flex: 1 }}>{mailError}</span>
                  <button onClick={() => setMailError('')} style={{ background: 'none', border: 'none', color: '#e57373', cursor: 'pointer', fontSize: 13 }}>✕</button>
                </div>
              )}
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('mailProviderLabel')}</label>
                <select
                  value={mailProvider}
                  onChange={e => setMailProvider(e.target.value)}
                  style={selectStyle}
                >
                  <option value="auto">auto</option>
                  <option value="smtp">smtp</option>
                  <option value="dev">dev</option>
                </select>
              </div>
              <div style={{ display: 'flex', gap: 8, marginBottom: 12 }}>
                <div style={{ flex: 3 }}>
                  <label style={labelStyle}>{t('smtpHost')}</label>
                  <input
                    value={mailForm.host}
                    onChange={e => { setMailForm({ ...mailForm, host: e.target.value }); setMailError(''); }}
                    placeholder="smtp.qq.com"
                    style={{
                      width: '100%', padding: '10px 12px', borderRadius: 8,
                      border: '1px solid #444', background: '#1a1a1a', color: '#eee',
                      fontSize: 13, outline: 'none', boxSizing: 'border-box',
                    }}
                  />
                </div>
                <div style={{ flex: 1 }}>
                  <label style={labelStyle}>{t('smtpPort')}</label>
                  <input
                    value={mailForm.port}
                    onChange={e => { setMailForm({ ...mailForm, port: e.target.value }); setMailError(''); }}
                    style={{
                      width: '100%', padding: '10px 12px', borderRadius: 8,
                      border: '1px solid #444', background: '#1a1a1a', color: '#eee',
                      fontSize: 13, outline: 'none', boxSizing: 'border-box',
                    }}
                  />
                </div>
              </div>
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('smtpUsername')}</label>
                <input
                  value={mailForm.username}
                  onChange={e => { setMailForm({ ...mailForm, username: e.target.value }); setMailError(''); }}
                  style={{
                    width: '100%', padding: '10px 12px', borderRadius: 8,
                    border: '1px solid #444', background: '#1a1a1a', color: '#eee',
                    fontSize: 13, outline: 'none', boxSizing: 'border-box',
                  }}
                />
              </div>
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('smtpPassword')}</label>
                <input
                  type="password"
                  autoComplete="new-password"
                  value={mailForm.password}
                  onChange={e => { setMailForm({ ...mailForm, password: e.target.value }); setMailError(''); }}
                  placeholder={mailCfg?.password_set ? t('smtpPasswordKeep') : t('smtpPassword')}
                  style={{
                    width: '100%', padding: '10px 12px', borderRadius: 8,
                    border: '1px solid #444', background: '#1a1a1a', color: '#eee',
                    fontSize: 13, outline: 'none', boxSizing: 'border-box',
                  }}
                />
              </div>
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('smtpFrom')}</label>
                <input
                  value={mailForm.from}
                  onChange={e => { setMailForm({ ...mailForm, from: e.target.value }); setMailError(''); }}
                  style={{
                    width: '100%', padding: '10px 12px', borderRadius: 8,
                    border: '1px solid #444', background: '#1a1a1a', color: '#eee',
                    fontSize: 13, outline: 'none', boxSizing: 'border-box',
                  }}
                />
              </div>
              <label style={{ display: 'flex', alignItems: 'center', gap: 8, color: '#ccc', fontSize: 13, marginBottom: 16, cursor: 'pointer' }}>
                <input
                  type="checkbox"
                  checked={mailAllowRegister}
                  onChange={e => setMailAllowRegister(e.target.checked)}
                  style={{ accentColor: '#1f6feb', width: 15, height: 15, cursor: 'pointer' }}
                />
                {t('mailAllowRegister')}
              </label>
              <div style={{ display: 'flex', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
                <button
                  onClick={saveMailConfig}
                  disabled={mailSaving}
                  style={{
                    padding: '8px 20px', borderRadius: 8, border: 'none',
                    background: mailSaving ? '#333' : '#1f6feb',
                    color: '#fff', cursor: mailSaving ? 'not-allowed' : 'pointer',
                    fontSize: 14, fontWeight: 500,
                  }}
                >
                  {mailSaving ? t('saving') : t('save')}
                </button>
                {mailCfg?.source === 'stored' && (
                  <button
                    onClick={clearStoredMailConfig}
                    disabled={mailSaving}
                    title={t('clearStoredMailConfigHint')}
                    style={{
                      padding: '8px 16px', borderRadius: 8, border: '1px solid #f87171',
                      background: 'transparent', color: '#f87171', cursor: mailSaving ? 'not-allowed' : 'pointer',
                      fontSize: 14,
                    }}
                  >
                    {t('clearStoredMailConfig')}
                  </button>
                )}
                {mailStatus === 'saved' && <span style={{ color: '#3fb950', fontSize: 13 }}>{t('saved')}</span>}
                {mailStatus === 'tested' && <span style={{ color: '#3fb950', fontSize: 13 }}>{t('testEmailSent')}</span>}
                {mailStatus === 'error' && <span style={{ color: '#f87171', fontSize: 13 }}>{t('failedToSave')}</span>}
              </div>
              <div style={{ display: 'flex', gap: 8, marginTop: 16 }}>
                <input
                  value={testEmail}
                  onChange={e => { setTestEmail(e.target.value); setMailError(''); }}
                  placeholder={t('testEmailPlaceholder')}
                  style={{
                    flex: 1, padding: '10px 12px', borderRadius: 8,
                    border: '1px solid #444', background: '#1a1a1a', color: '#eee',
                    fontSize: 13, outline: 'none', boxSizing: 'border-box',
                  }}
                />
                <button
                  onClick={sendTestMail}
                  disabled={testBusy || mailSaving}
                  style={{
                    padding: '8px 16px', borderRadius: 8, border: '1px solid #1f6feb',
                    background: 'transparent', color: '#58a6ff',
                    cursor: (testBusy || mailSaving) ? 'not-allowed' : 'pointer',
                    fontSize: 13, fontWeight: 500, whiteSpace: 'nowrap',
                  }}
                >
                  {t('sendTestEmail')}
                </button>
              </div>
            </>
          )}
        </div>
      )}

      {/* Full-duplex conversation model (admin only) */}
      {isAdmin && (
        <div style={{ ...cardStyle, marginTop: 16 }}>
          <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <span style={{ fontSize: 20 }}>🎧</span> {t('realtimeModelSection')}
            {voiceCfg && (
              <span style={{ ...tagStyle, background: voiceCfg.hybrid_active ? '#23863622' : '#f0883e22', color: voiceCfg.hybrid_active ? '#3fb950' : '#f0883e' }}>
                {voiceCfg.hybrid_active ? t('realtimeModelActiveTag') : t('realtimeModelInactiveTag')}
              </span>
            )}
            {voiceCfg && (
              <span style={{ ...tagStyle, background: '#1f6feb22', color: '#58a6ff' }}>
                {voiceCfg.source === 'stored' ? t('mailSourceStored') : t('mailSourceEnv')}
              </span>
            )}
          </h3>
          <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6, marginBottom: 12 }}>
            {t('realtimeModelDesc')}
          </div>
          {voiceLoading ? (
            <div style={{ color: '#888', fontSize: 13 }}>{t('loading')}</div>
          ) : (
            <>
              {voiceSection === 'realtime' && voiceError && (
                <div style={{
                  padding: '8px 12px', marginBottom: 12, borderRadius: 6,
                  background: '#3a1f1f', border: '1px solid #e5393555', color: '#e57373', fontSize: 12,
                  display: 'flex', alignItems: 'center', gap: 8,
                }}>
                  <span style={{ flex: 1 }}>{voiceError}</span>
                  <button onClick={() => setVoiceError('')} style={{ background: 'none', border: 'none', color: '#e57373', cursor: 'pointer', fontSize: 13 }}>✕</button>
                </div>
              )}
              {(() => {
                const hasKey = voiceCfg?.api_key_set || voiceForm.apiKey.trim() !== '';
                if (!voiceForm.hybrid) return <div style={noticeStyle}>{t('realtimeModelOffHint')}</div>;
                if (voiceForm.backend === 'local') return <div style={noticeStyle}>{t('realtimeModelLocalHint')}</div>;
                if (!hasKey || !voiceForm.workspaceId.trim()) return <div style={noticeStyle}>{t('realtimeModelMissingHint')}</div>;
                return null;
              })()}
              <div style={{ marginBottom: 12 }}>
                <label style={{ display: 'flex', alignItems: 'center', gap: 10, cursor: 'pointer' }}>
                  <input
                    type="checkbox"
                    checked={voiceForm.hybrid}
                    onChange={e => { setVoiceForm({ ...voiceForm, hybrid: e.target.checked }); setVoiceError(''); }}
                    style={{ width: 16, height: 16, accentColor: '#1f6feb', cursor: 'pointer' }}
                  />
                  <span style={{ color: '#e6edf3', fontSize: 14 }}>{t('realtimeModelEnabled')}</span>
                </label>
                <div style={{ color: '#666', fontSize: 12, marginTop: 6 }}>{t('realtimeModelEnabledHint')}</div>
              </div>
              <div style={{ display: 'flex', gap: 8, marginBottom: 6 }}>
                <div style={{ flex: 1 }}>
                  <label style={labelStyle}>{t('realtimeModelName')}</label>
                  <input
                    list="realtime-model-presets"
                    value={voiceForm.asrModel}
                    onChange={e => updateRealtimeTarget({ asrModel: e.target.value })}
                    placeholder="qwen3.8-omni-flash-realtime"
                    style={fieldStyle}
                  />
                  <datalist id="realtime-model-presets">
                    <option value="qwen3.8-omni-flash-realtime" />
                  </datalist>
                </div>
                <div style={{ flex: 1 }}>
                  <label style={labelStyle}>{t('realtimeVoice')}</label>
                  <input
                    value={voiceForm.realtimeVoice}
                    onChange={e => { setVoiceForm({ ...voiceForm, realtimeVoice: e.target.value }); setVoiceError(''); }}
                    placeholder="Tina"
                    style={fieldStyle}
                  />
                </div>
              </div>
              <div style={{ color: '#666', fontSize: 12, marginBottom: 12 }}>{t('realtimeModelNameHint')}</div>
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('voiceApiKey')}</label>
                <input
                  type="password"
                  autoComplete="new-password"
                  value={voiceForm.apiKey}
                  onChange={e => { setVoiceForm({ ...voiceForm, apiKey: e.target.value }); setVoiceError(''); }}
                  placeholder={voiceCfg?.api_key_set ? t('voiceApiKeyKeep') : t('voiceApiKeyPlaceholder')}
                  style={fieldStyle}
                />
              </div>
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('voiceWorkspaceId')}</label>
                <input
                  value={voiceForm.workspaceId}
                  onChange={e => updateRealtimeTarget({ workspaceId: e.target.value })}
                  placeholder="llm-xxxxxxxxxxxx"
                  style={fieldStyle}
                />
                <div style={{ color: '#666', fontSize: 12, marginTop: 6 }}>{t('voiceWorkspaceIdHint')}</div>
              </div>
              <div style={{ marginBottom: 16 }}>
                <label style={labelStyle}>{t('realtimeEndpoint')}</label>
                <input
                  value={voiceForm.asrUrl}
                  onChange={e => { setVoiceForm({ ...voiceForm, asrUrl: e.target.value }); setVoiceError(''); }}
                  placeholder={defaultRealtimeUrl(voiceForm.workspaceId, voiceForm.asrModel) || 'wss://{workspace}.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime'}
                  style={fieldStyle}
                />
                <div style={{ color: '#666', fontSize: 12, marginTop: 6 }}>{t('realtimeEndpointHint')}</div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
                <button
                  onClick={() => saveVoiceConfig('realtime')}
                  disabled={voiceSaving}
                  style={{
                    padding: '8px 20px', borderRadius: 8, border: 'none',
                    background: voiceSaving ? '#333' : '#1f6feb',
                    color: '#fff', cursor: voiceSaving ? 'not-allowed' : 'pointer',
                    fontSize: 14, fontWeight: 500,
                  }}
                >
                  {voiceSaving ? t('saving') : t('save')}
                </button>
                {voiceSection === 'realtime' && voiceStatus === 'saved' && <span style={{ color: '#3fb950', fontSize: 13 }}>{t('saved')}</span>}
                {voiceSection === 'realtime' && voiceStatus === 'error' && <span style={{ color: '#f87171', fontSize: 13 }}>{t('failedToSave')}</span>}
              </div>
            </>
          )}
        </div>
      )}

      {/* Voice Service Section (admin only) */}
      {isAdmin && (
        <div style={{ ...cardStyle, marginTop: 16 }}>
          <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <span style={{ fontSize: 20 }}>🎙</span> {t('voiceSettingsSection')}
            {voiceCfg && (
              <span style={{ ...tagStyle, background: voiceCfg.enabled ? '#23863622' : '#f0883e22', color: voiceCfg.enabled ? '#3fb950' : '#f0883e' }}>
                {voiceCfg.enabled ? t('voiceEnabledTag') : t('voiceDisabledTag')}
              </span>
            )}
            {voiceCfg && (
              <span style={{ ...tagStyle, background: '#1f6feb22', color: '#58a6ff' }}>
                {voiceCfg.source === 'stored' ? t('mailSourceStored') : t('mailSourceEnv')}
              </span>
            )}
          </h3>
          <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6, marginBottom: 12 }}>
            {t('voiceSettingsDesc')}
          </div>
          {voiceLoading ? (
            <div style={{ color: '#888', fontSize: 13 }}>{t('loading')}</div>
          ) : (
            <>
              {voiceSection === 'service' && voiceError && (
                <div style={{
                  padding: '8px 12px', marginBottom: 12, borderRadius: 6,
                  background: '#3a1f1f', border: '1px solid #e5393555', color: '#e57373', fontSize: 12,
                  display: 'flex', alignItems: 'center', gap: 8,
                }}>
                  <span style={{ flex: 1 }}>{voiceError}</span>
                  <button onClick={() => setVoiceError('')} style={{ background: 'none', border: 'none', color: '#e57373', cursor: 'pointer', fontSize: 13 }}>✕</button>
                </div>
              )}
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('voiceBackend')}</label>
                <select
                  value={voiceForm.backend}
                  onChange={e => { setVoiceForm({ ...voiceForm, backend: e.target.value as 'cloud' | 'local' }); setVoiceError(''); }}
                  style={fieldStyle}
                >
                  <option value="cloud">{t('voiceBackendCloud')}</option>
                  <option value="local">{t('voiceBackendLocal')}</option>
                </select>
                <div style={{ color: '#666', fontSize: 12, marginTop: 6 }}>
                  {voiceForm.backend === 'cloud' ? t('voiceBackendCloudHint') : t('voiceBackendLocalHint')}
                </div>
              </div>
              {voiceForm.backend === 'cloud' ? (
                <>
              <div style={noticeStyle}>{t('voiceCloudSharedHint')}</div>
              <div style={{ display: 'flex', gap: 8, marginBottom: 16 }}>
                <div style={{ flex: 1 }}>
                  <label style={labelStyle}>{t('voiceTtsModel')}</label>
                  <input
                    value={voiceForm.ttsModel}
                    onChange={e => { setVoiceForm({ ...voiceForm, ttsModel: e.target.value }); setVoiceError(''); }}
                    placeholder="qwen-audio-3.1-tts-plus"
                    style={fieldStyle}
                  />
                </div>
                <div style={{ flex: 1 }}>
                  <label style={labelStyle}>{t('voiceTtsVoice')}</label>
                  <input
                    value={voiceForm.ttsVoice}
                    onChange={e => { setVoiceForm({ ...voiceForm, ttsVoice: e.target.value }); setVoiceError(''); }}
                    placeholder="longanlingxin_v3.1"
                    style={fieldStyle}
                  />
                </div>
              </div>
                </>
              ) : (
                <>
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('voiceLocalAsrUrl')}</label>
                <input
                  value={voiceForm.localAsrUrl}
                  onChange={e => { setVoiceForm({ ...voiceForm, localAsrUrl: e.target.value }); setVoiceError(''); }}
                  placeholder="ws://127.0.0.1:50061/asr"
                  style={fieldStyle}
                />
              </div>
              <div style={{ marginBottom: 12 }}>
                <label style={labelStyle}>{t('voiceLocalTtsUrl')}</label>
                <input
                  value={voiceForm.localTtsUrl}
                  onChange={e => { setVoiceForm({ ...voiceForm, localTtsUrl: e.target.value }); setVoiceError(''); }}
                  placeholder="ws://127.0.0.1:50061/tts"
                  style={fieldStyle}
                />
              </div>
              <div style={{ marginBottom: 16 }}>
                <label style={labelStyle}>{t('voiceLocalVoice')}</label>
                <input
                  value={voiceForm.localVoice}
                  onChange={e => { setVoiceForm({ ...voiceForm, localVoice: e.target.value }); setVoiceError(''); }}
                  placeholder="0"
                  style={fieldStyle}
                />
              </div>
                </>
              )}
              <div style={{ display: 'flex', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
                <button
                  onClick={() => saveVoiceConfig('service')}
                  disabled={voiceSaving}
                  style={{
                    padding: '8px 20px', borderRadius: 8, border: 'none',
                    background: voiceSaving ? '#333' : '#1f6feb',
                    color: '#fff', cursor: voiceSaving ? 'not-allowed' : 'pointer',
                    fontSize: 14, fontWeight: 500,
                  }}
                >
                  {voiceSaving ? t('saving') : t('save')}
                </button>
                {voiceCfg?.source === 'stored' && (
                  <button
                    onClick={clearStoredVoiceConfig}
                    disabled={voiceSaving}
                    title={t('clearStoredVoiceConfigHint')}
                    style={{
                      padding: '8px 16px', borderRadius: 8, border: '1px solid #f87171',
                      background: 'transparent', color: '#f87171', cursor: voiceSaving ? 'not-allowed' : 'pointer',
                      fontSize: 14,
                    }}
                  >
                    {t('clearStoredVoiceConfig')}
                  </button>
                )}
                {voiceSection === 'service' && voiceStatus === 'saved' && <span style={{ color: '#3fb950', fontSize: 13 }}>{t('saved')}</span>}
                {voiceSection === 'service' && voiceStatus === 'error' && <span style={{ color: '#f87171', fontSize: 13 }}>{t('failedToSave')}</span>}
              </div>
            </>
          )}
        </div>
      )}

      {/* Voiceprint enrollment (A4) — every user, gate applies to local ASR */}
      <div style={{ ...cardStyle, marginTop: 16 }}>
        <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          <span style={{ fontSize: 20 }}>🔐</span> {t('vpSection')}
          {vpInfo && (
            <span style={{ ...tagStyle, background: vpInfo.enrolled ? '#23863622' : '#8b949e22', color: vpInfo.enrolled ? '#3fb950' : '#8b949e' }}>
              {vpInfo.enrolled ? t('vpEnrolledTag') : t('vpNotEnrolled')}
            </span>
          )}
        </h3>
        <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6, marginBottom: 12 }}>
          {t('vpDesc')}
        </div>
        {vpError && (
          <div style={{
            padding: '8px 12px', marginBottom: 12, borderRadius: 6,
            background: '#3a1f1f', border: '1px solid #e5393555', color: '#e57373', fontSize: 12,
            display: 'flex', alignItems: 'center', gap: 8,
          }}>
            <span style={{ flex: 1 }}>{vpError}</span>
            <button onClick={() => setVpError('')} style={{ background: 'none', border: 'none', color: '#e57373', cursor: 'pointer', fontSize: 13 }}>✕</button>
          </div>
        )}
        {vpNotice && <div style={{ color: '#3fb950', fontSize: 13, marginBottom: 12 }}>{vpNotice}</div>}
        {vpInfo?.enrolled && vpInfo.created_at && (
          <div style={{ color: '#666', fontSize: 12, marginBottom: 12 }}>
            {t('vpEnrolledAt')}{new Date(vpInfo.created_at).toLocaleString()}
          </div>
        )}
        {vpRec ? (
          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 14, marginBottom: 8 }}>
              <span style={{ color: '#f85149' }}>●</span>
              {t('vpRecLabel')} {vpRec.index + 1}/3 · {vpRec.left}s
            </div>
            <div style={{ color: '#666', fontSize: 12, marginBottom: 12 }}>{t('vpRecHint')}</div>
            <button
              onClick={() => { vpCancelRef.current = true; }}
              style={{
                padding: '8px 16px', borderRadius: 8, border: '1px solid #444',
                background: 'transparent', color: '#aaa', cursor: 'pointer', fontSize: 14,
              }}
            >
              {t('vpCancel')}
            </button>
          </div>
        ) : vpBusy ? (
          <div style={{ color: '#888', fontSize: 13 }}>{t('vpUploading')}</div>
        ) : (
          <div style={{ display: 'flex', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
            <button
              onClick={enrollVoiceprint}
              style={{
                padding: '8px 20px', borderRadius: 8, border: 'none',
                background: '#1f6feb', color: '#fff', cursor: 'pointer',
                fontSize: 14, fontWeight: 500,
              }}
            >
              {vpInfo?.enrolled ? t('vpReEnroll') : t('vpEnroll')}
            </button>
            {vpInfo?.enrolled && (
              <button
                onClick={deleteVoiceprint}
                style={{
                  padding: '8px 16px', borderRadius: 8, border: '1px solid #f87171',
                  background: 'transparent', color: '#f87171', cursor: 'pointer', fontSize: 14,
                }}
              >
                {t('vpDelete')}
              </button>
            )}
          </div>
        )}
      </div>

      {/* Language Section */}
      <div style={{ ...cardStyle, marginTop: 16 }}>
        <h3 style={{ fontSize: 16, marginBottom: 16, display: 'flex', alignItems: 'center', gap: 8 }}>
          <span style={{ fontSize: 20 }}>🌐</span> {t('language')}
        </h3>
        <div style={{ display: 'flex', gap: 8 }}>
          {(['zh', 'en'] as const).map((l) => (
            <button
              key={l}
              onClick={() => setLang(l)}
              style={{
                flex: 1,
                padding: '10px 16px',
                borderRadius: 8,
                border: lang === l ? '1px solid #1f6feb' : '1px solid #444',
                background: lang === l ? '#1f6feb22' : 'transparent',
                color: lang === l ? '#58a6ff' : '#aaa',
                cursor: 'pointer',
                fontSize: 14,
                fontWeight: lang === l ? 600 : 400,
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'center',
                gap: 6,
              }}
            >
              {l === 'zh' ? '🇨🇳 ' : '🇬🇧 '}
              {l === 'zh' ? t('chinese') : t('english')}
            </button>
          ))}
        </div>
      </div>

      {/* Memory Section */}
      <div style={{ ...cardStyle, marginTop: 16 }}>
        <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8 }}>
          <span style={{ fontSize: 20 }}>🧠</span> {t('memory')}
        </h3>
        <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6 }}>
          {t('memoryDesc')}
        </div>
      </div>

      {/* Skills Section */}
      <div style={{ ...cardStyle, marginTop: 16 }}>
        <h3 style={{ fontSize: 16, marginBottom: 8, display: 'flex', alignItems: 'center', gap: 8 }}>
          <span style={{ fontSize: 20 }}>⚡</span> {t('skills')}
        </h3>
        <div style={{ color: '#888', fontSize: 13, lineHeight: 1.6 }}>
          {t('skillsDesc')}
        </div>
      </div>
    </div>
  );
}
