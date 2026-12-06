"""
Voice-Lite: local full-duplex speech sidecar (Plan B, pure CPU).

One process serves both speech transports over plain WebSocket, speaking the
contract from docs/LOCAL_VOICE_DEPLOYMENT.md §4 so the jcowork gateway can
swap cloud <-> local without any orchestration change:

- /asr : binary 16 kHz s16le mono PCM upstream; JSON ready / speech_started /
         speech_stopped / partial / final / error downstream.
         Primary: Qwen3-ASR-1.7B (5-bit MLX, Apple Silicon) transcribing
         silero-VAD-segmented utterances; throttled re-transcription of the
         growing buffer provides live partials. Fallback: streaming
         paraformer / zipformer (sherpa-onnx, pure CPU) elsewhere.
- /tts : JSON start / text / finish upstream; binary 24 kHz s16le mono PCM
         + JSON done / error downstream. Sentence-level synthesis with
         Kokoro-82M-v1.1-zh (MLX, Apple Silicon) or vits-melo-tts-zh_en
         (sherpa-onnx) elsewhere; every sentence is loudness-normalized
         so playback volume stays steady across sentences.
- /health : readiness probe for setup scripts and operators.

Usage:
    python app.py            # models auto-discovered under MODELS_DIR
Environment:
    VOICE_LITE_MODELS_DIR  (default ~/.jcowork/data/models/voice-lite)
    VOICE_LITE_HOST        (default 127.0.0.1)
    VOICE_LITE_PORT        (default 50061)
    VOICE_LITE_THREADS     (default 2, per model)
    VOICE_LITE_ASR         ("qwen" | "sherpa"; default auto: qwen when available)
    VOICE_LITE_TTS         ("qwen3" | "kokoro" | "melo"; default auto: qwen3 when available)
    VOICE_LITE_TTS_VOICE   (voice pin; default: one fixed voice per backend for consistency)
    VOICE_LITE_TTS_INSTRUCT (Qwen3-TTS style instruction; default: CCTV news-anchor broadcast tone)
    VOICE_LITE_AEC         ("on" | "off"; default on: server-side echo cancellation)
"""

import asyncio
import base64
import glob
import json
import logging
import os
import platform
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import asynccontextmanager
from pathlib import Path

import numpy as np
import sherpa_onnx
import uvicorn
from fastapi import FastAPI, WebSocket, WebSocketDisconnect
from fastapi.responses import JSONResponse

logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
log = logging.getLogger("voice-lite")

MODELS_DIR = Path(
    os.environ.get(
        "VOICE_LITE_MODELS_DIR",
        str(Path.home() / ".jcowork" / "data" / "models" / "voice-lite"),
    )
)
HOST = os.environ.get("VOICE_LITE_HOST", "127.0.0.1")
PORT = int(os.environ.get("VOICE_LITE_PORT", "50061"))
THREADS = int(os.environ.get("VOICE_LITE_THREADS", "2"))

ASR_DIR = MODELS_DIR / "sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20"
PARAFORMER_DIR = MODELS_DIR / "sherpa-onnx-streaming-paraformer-bilingual-zh-en"
QWEN_DIR = MODELS_DIR / "Qwen3-ASR-1.7B-5bit"
KOKORO_DIR = MODELS_DIR / "Kokoro-82M-v1.1-zh-mlx"
QWEN3_TTS_DIR = MODELS_DIR / "Qwen3-TTS-12Hz-1.7B-CustomVoice-8bit"
TTS_DIR = MODELS_DIR / "vits-melo-tts-zh_en"
SPK_DIR = MODELS_DIR / "3dspeaker-campplus-zh"
VAD_PATH = MODELS_DIR / "silero_vad.onnx"
ASR_PREF = os.environ.get("VOICE_LITE_ASR", "auto").lower()
TTS_PREF = os.environ.get("VOICE_LITE_TTS", "auto").lower()
TTS_VOICE_PIN = os.environ.get("VOICE_LITE_TTS_VOICE", "").strip()
# Broadcast style is pinned to ONE voice: the gateway speaker id is ignored so
# every sentence sounds like the same person. Uncle_Fu is the low, mellow mature
# male preset — closest to a CCTV news anchor; the instruct keeps the delivery
# solemn and authoritative (新闻联播播音风) across sentences.
QWEN3_VOICE = TTS_VOICE_PIN or "Uncle_Fu"
QWEN3_INSTRUCT = os.environ.get(
    "VOICE_LITE_TTS_INSTRUCT",
    # Keep it short: instruct tokens are prefilled per sentence — the 66-char
    # version cost ~2s extra TTFA vs this one (measured 5.1s -> 3.0s).
    "新闻联播播音员风格，普通话标准，庄重沉稳，字正腔圆，节奏平稳。",
)
# Lower than the model default 0.9: less prosody drift between sentences.
QWEN3_TEMPERATURE = 0.6
KOKORO_VOICE = TTS_VOICE_PIN or "zf_001"
KOKORO_VOICES = ["zf_001", "zf_002", "zm_010", "zm_011"]

TARGET_RATE = 24000  # gateway/browser contract: 24 kHz s16le mono
FRAME_BYTES = 1920  # 40 ms at 24 kHz

recognizer = None
qwen_model = None
asr_backend = "none"
vad_model_path = None
tts = None
mlx_tts = None
tts_backend = "none"
tts_lock = threading.Lock()  # OfflineTts.generate is not re-entrant
# MLX generate is not re-entrant either; one worker serializes all Qwen3-ASR
# calls (partials skip when a job is in flight, finals queue behind it).
mlx_lock = threading.Lock()
asr_executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="qwen-asr")
# A4 voiceprint: CAM++ zh speaker embeddings. Optional — when the model is
# absent or fails to load, finals simply carry no "spk" and the gateway
# skips the voiceprint gate (fail-open).
spk_extractor = None
spk_executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="spk-embed")

# ── A1: server-side acoustic echo cancellation ─────────────────────────
# The browser plays our TTS and the mic picks it back up; WKWebView's
# built-in AEC is unreliable, so every VAD onset used to kill the reply
# before its first audio packet. We own the TTS signal, so we keep a ring
# buffer of what was sent, estimate the round-trip delay by FFT
# cross-correlation, and subtract the aligned reference with an NLMS
# adaptive filter BEFORE VAD/ASR. Double-talk freezes adaptation so a real
# interruption is never cancelled away. VOICE_LITE_AEC=off disables it.
AEC_ENABLED = os.environ.get("VOICE_LITE_AEC", "on").lower() not in ("off", "0", "false", "no")


class EchoReference:
    """Ring buffer of recently sent TTS, resampled to 16 kHz.

    Samples are addressed on an absolute monotonic clock (index = t * SR)
    shared with the mic side, so the delay estimate is a plain index shift.
    Single-machine deployment: one shared reference across calls.
    """

    SR = 16000
    CAP = 20 * SR  # 20 s of history

    def __init__(self):
        self.buf = np.zeros(self.CAP, dtype=np.float32)
        self.end = 0  # absolute index one past the last written sample

    def push(self, pcm24: bytes):
        x = np.frombuffer(pcm24, dtype=np.int16).astype(np.float32) / 32768.0
        if len(x) == 0:
            return
        n16 = max(1, int(round(len(x) * self.SR / TARGET_RATE)))
        r = np.interp(
            np.linspace(0, len(x) - 1, n16), np.arange(len(x)), x
        ).astype(np.float32)
        start = int(time.monotonic() * self.SR)
        if start + n16 < self.end:
            return  # clock went backwards; skip rather than corrupt
        for i in range(0, n16, self.CAP):
            chunk = r[i : i + self.CAP]
            pos = (start + i) % self.CAP
            room = self.CAP - pos
            self.buf[pos : pos + min(room, len(chunk))] = chunk[:room]
            if len(chunk) > room:
                self.buf[: len(chunk) - room] = chunk[room:]
        self.end = start + n16

    def slice(self, start: int, n: int) -> np.ndarray:
        """Absolute-index slice; out-of-range samples read as silence."""
        out = np.zeros(n, dtype=np.float32)
        lo = max(start, self.end - self.CAP)
        hi = min(start + n, self.end)
        if hi <= lo:
            return out
        s = lo % self.CAP
        e = hi % self.CAP
        if s < e:
            out[lo - start : hi - start] = self.buf[s:e]
        else:
            first = self.CAP - s
            out[lo - start : lo - start + first] = self.buf[s:]
            out[lo - start + first : hi - start] = self.buf[:e]
        return out


class EchoCanceller:
    """Per-call NLMS canceller over the shared EchoReference."""

    SR = 16000
    TAPS = 512  # 32 ms filter tail (direct-path echo + device jitter)
    SEARCH_MAX = int(2.0 * SR)  # delay search window: 0–2 s
    SEARCH_EVERY = int(0.1 * SR)  # re-estimate 10x/s for a fast first lock
    HIST = int(0.5 * SR)  # mic window used for correlation (reliable lag)
    MU = 0.3  # NLMS step size (fast convergence; noise floor limits ERLE)

    def __init__(self, ref: EchoReference):
        self.ref = ref
        self.w = np.zeros(self.TAPS, dtype=np.float32)
        self.delay = 0
        self.mic_pos = None
        self.mic_end = 0
        self.mic_hist = np.zeros(0, dtype=np.float32)
        self.last_search = 0
        self.locked = False  # first confident delay lock achieved
        self.pending_delay = None  # candidate re-lock awaiting confirmation
        self.pending_count = 0
        self.erle_mic = 0.0
        self.erle_res = 0.0
        self.erle_at = time.monotonic()
        # True while the mic frame is essentially our own TTS coming back;
        # the ASR paths mute such frames so echo never reaches VAD/Agent.
        self.echo_dominant = False

    def _estimate_delay(self):
        m = self.mic_hist
        # Silence-dominated windows give random correlation peaks; wait
        # until real echo energy is present before locking a lag.
        if float(np.dot(m, m)) < 5e-5 * len(m):
            return
        d = self.SEARCH_MAX
        # mic_hist ends at the CURRENT frame end (mic_pos + frame), so the
        # correlation window must be anchored there — anchoring at mic_pos
        # shifts the estimate by one frame.
        end = self.mic_end
        win = self.ref.slice(end - len(m) - d, len(m) + d)
        if float(np.dot(win, win)) < 1e-6:
            return
        nfft = 1 << (len(win) + len(m)).bit_length()
        corr = np.fft.irfft(
            np.fft.rfft(win, nfft) * np.conj(np.fft.rfft(m, nfft)), nfft
        )
        k = int(np.argmax(corr[: d + 1]))
        norm = np.sqrt(float(np.dot(win[k : k + len(m)], win[k : k + len(m)])) * np.dot(m, m)) + 1e-9
        was_locked = self.locked
        if corr[k] / norm < (0.7 if was_locked else 0.6):
            # First lock needs a confident match (the pre-lock guard covers
            # the wait); re-locks demand even more — a weak peak is usually
            # near-end speech correlating with unrelated reference content.
            return  # keep the previous delay
        new = d - k
        self.locked = True
        if self.delay == 0 or abs(new - self.delay) > self.TAPS:
            if self.delay != 0:
                # Re-lock hysteresis: a big jump must be confirmed by 3
                # consecutive estimates (~0.3 s) before resetting the
                # trained filter — one-off jitter peaks must not churn it.
                if self.pending_delay is not None and abs(new - self.pending_delay) <= self.TAPS // 4:
                    self.pending_count += 1
                else:
                    self.pending_delay = new
                    self.pending_count = 1
                if self.pending_count < 3:
                    return
                self.pending_delay = None
                self.pending_count = 0
            # (Re)lock: snap to the new lag, drop stale filter state and
            # seed the center tap with the least-squares gain so cancellation
            # is immediate instead of waiting for NLMS to converge.
            self.delay = new
            self.w[:] = 0
            seg = win[k : k + len(m)]
            gain = float(corr[k]) / (float(np.dot(seg, seg)) + 1e-9)
            self.w[-1] = float(np.clip(gain, -2.0, 2.0))
        else:
            self.pending_delay = None
            self.pending_count = 0
        # Smaller refinements are intentionally ignored once locked: the
        # 32 ms filter tail absorbs device jitter around the locked lag.

    def process(self, mic: np.ndarray, now: float = None) -> np.ndarray:
        n = len(mic)
        if now is not None:
            # Offline tests pin the mic clock to the ideal sample timeline.
            self.mic_pos = int(now * self.SR)
        elif self.mic_pos is None:
            # Anchor once, then count samples: the mic timeline must stay
            # continuous even when frames arrive in bursts (event-loop
            # congestion). The delay estimate absorbs the constant offset
            # between the client's send clock and our processing clock.
            self.mic_pos = int(time.monotonic() * self.SR)
        if self.ref.end == 0:
            self.mic_pos += n
            return mic  # nothing played yet
        self.mic_hist = np.concatenate([self.mic_hist, mic])[-self.HIST :]
        self.mic_end = self.mic_pos + n
        if (
            self.mic_pos - self.last_search >= self.SEARCH_EVERY
            and len(self.mic_hist) >= self.HIST
            and self.ref.end > self.mic_pos - (self.SEARCH_MAX + 2 * self.SR)
        ):
            # Once locked, only re-search while the reference still carries
            # energy at the locked lag — otherwise near-end speech could
            # spuriously re-lock the delay onto unrelated reference content.
            probe = self.ref.slice(self.mic_end - self.delay - self.HIST, self.HIST)
            if not self.locked or float(np.dot(probe, probe)) > 1e-5 * self.HIST:
                self.last_search = self.mic_pos
                self._estimate_delay()
        # Aligned reference window with TAPS-1 pre-roll for the filter history.
        ref_win = self.ref.slice(self.mic_pos - self.delay - self.TAPS + 1, n + self.TAPS - 1)
        ref_center = ref_win[self.TAPS - 1 : self.TAPS - 1 + n]
        # Filter output over the whole window: 'valid' on ref_win (n+TAPS-1
        # samples) yields exactly n outputs; convolving ref_center (n<TAPS)
        # would silently swap operands and truncate.
        y_hat = np.convolve(ref_win, self.w[::-1], mode="valid")
        mic_e = float(np.dot(mic, mic))
        echo_e = float(np.dot(y_hat, y_hat))
        ref_e = float(np.dot(ref_center, ref_center))
        # Double-talk: mic far louder than BOTH the predicted echo and the
        # aligned reference energy → a real speaker is present; freeze
        # adaptation, keep subtracting. The reference term matters at cold
        # start: y_hat≈0 there, and using it alone would freeze the filter
        # on pure echo and it would never converge.
        near_end = mic_e > 4.0 * max(echo_e, ref_e) + 1e-4 * n
        # Low-excitation gate: with a (near-)silent reference the NLMS
        # normalization amplifies mic noise into the filter weights; only
        # adapt while the reference actually carries energy.
        adapt = (not near_end) and ref_e > 1e-5 * n
        out = np.empty(n, dtype=np.float32)
        w = self.w
        for i in range(n):
            x = ref_win[i : i + self.TAPS]
            e = mic[i] - float(np.dot(w, x))
            out[i] = e
            if adapt:
                w += (self.MU * e / (float(np.dot(x, x)) + 1e-3)) * x
        self.mic_pos += n
        # Echo dominance: raw mic strongly correlates with the aligned
        # reference and no louder near-end speaker is present. Threshold
        # 0.75 keeps equal-level double-talk (corr ~0.6) classified as speech.
        rc = float(np.dot(mic, ref_center))
        rn = np.sqrt(mic_e * ref_e) + 1e-9
        self.echo_dominant = (not near_end) and rc / rn > 0.75
        # Pre-lock guard: until the first delay lock the filter cannot cancel
        # anything, so the leading echo would leak into VAD. Match the frame
        # against the reference over the whole 0–2 s search window (synthesis
        # pushes ahead of playback, so wall-clock freshness is unreliable);
        # a strongly matching frame is echo and gets muted, while a louder
        # near-end speaker (mic energy above 4x the matched echo) passes.
        if not self.locked:
            win = self.ref.slice(self.mic_end - n - self.SEARCH_MAX, n + self.SEARCH_MAX)
            if float(np.dot(win, win)) > 1e-6:
                nfft = 1 << (len(win) + n).bit_length()
                corr = np.fft.irfft(
                    np.fft.rfft(win, nfft) * np.conj(np.fft.rfft(mic, nfft)), nfft
                )
                k = int(np.argmax(corr[: self.SEARCH_MAX + 1]))
                seg_e = float(np.dot(win[k : k + n], win[k : k + n])) + 1e-9
                pred_e = float(corr[k]) * float(corr[k]) / seg_e
                match = float(corr[k]) / (np.sqrt(seg_e * mic_e) + 1e-9)
                # 40 ms frames correlate weakly at onsets/transitions; 0.35
                # still separates echo from unrelated near-end speech, and
                # the energy guard below keeps louder real speakers passing.
                if match > 0.35 and mic_e <= 4.0 * pred_e + 1e-4 * n:
                    self.echo_dominant = True
        # ERLE attribution every 10 s while echo is actually present.
        if ref_e > 1e-5 * n:
            self.erle_mic += mic_e
            self.erle_res += float(np.dot(out, out))
        now = time.monotonic()
        if now - self.erle_at >= 10.0:
            if self.erle_mic > 1e-6 and self.erle_res > 1e-12:
                log.info(
                    "AEC ERLE %.1f dB (delay %d ms)",
                    10 * np.log10(self.erle_mic / self.erle_res),
                    self.delay * 1000 // self.SR,
                )
            self.erle_mic = self.erle_res = 0.0
            self.erle_at = now
        return out


echo_ref = EchoReference() if AEC_ENABLED else None


def _pick(patterns):
    for p in patterns:
        hits = sorted(glob.glob(str(p)))
        if hits:
            return hits[0]
    return None


def _pick_fp32(directory, stem):
    hits = [p for p in sorted(glob.glob(str(directory / f"{stem}*.onnx"))) if "int8" not in p]
    return hits[0] if hits else None


def _load_qwen():
    """Qwen3-ASR-1.7B (5-bit MLX) — Apple Silicon only, offline utterance ASR."""
    global qwen_model, asr_backend
    if ASR_PREF == "sherpa":
        return
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        log.info("Qwen3-ASR skipped: MLX requires Apple Silicon")
        return
    if not (QWEN_DIR / "config.json").exists():
        log.info("Qwen3-ASR model absent at %s — run scripts/setup-voice-lite.sh", QWEN_DIR)
        return
    try:
        from mlx_audio.stt.utils import load_model

        qwen_model = load_model(str(QWEN_DIR))
        # Warm the Metal kernels so the first real utterance pays no compile cost.
        qwen_model.generate(np.zeros(16000, dtype=np.float32), verbose=False)
        asr_backend = "qwen"
        log.info("ASR ready: Qwen3-ASR-1.7B-5bit (MLX)")
    except Exception:
        qwen_model = None
        log.exception("Qwen3-ASR load failed — falling back to sherpa-onnx")


def _load_sherpa_asr():
    global recognizer, asr_backend
    try:
        # Streaming paraformer (FunASR export) is markedly stronger on Chinese
        # than the 2023-02 zipformer; fp32 because int8 quantization of the
        # zipformer produced duplicated tokens ("大大大模型型") on real mic
        # audio. Endpoint rules mirror the cloud server_vad feel (~700 ms).
        endpoint_rules = dict(
            enable_endpoint_detection=True,
            rule1_min_trailing_silence=1.2,
            rule2_min_trailing_silence=0.7,
            rule3_min_utterance_length=60,
        )
        p_enc = _pick([PARAFORMER_DIR / "encoder.onnx"])
        p_dec = _pick([PARAFORMER_DIR / "decoder.onnx"])
        p_tokens = PARAFORMER_DIR / "tokens.txt"
        if p_enc and p_dec and p_tokens.exists():
            recognizer = sherpa_onnx.OnlineRecognizer.from_paraformer(
                tokens=str(p_tokens),
                encoder=p_enc,
                decoder=p_dec,
                num_threads=THREADS,
                sample_rate=16000,
                feature_dim=80,
                decoding_method="greedy_search",
                provider="cpu",
                **endpoint_rules,
            )
            log.info("ASR ready: streaming-paraformer-bilingual-zh-en (fp32)")
        else:
            encoder = _pick_fp32(ASR_DIR, "encoder")
            decoder = _pick_fp32(ASR_DIR, "decoder")
            joiner = _pick_fp32(ASR_DIR, "joiner")
            tokens = ASR_DIR / "tokens.txt"
            if encoder and decoder and joiner and tokens.exists():
                recognizer = sherpa_onnx.OnlineRecognizer.from_transducer(
                    encoder=encoder,
                    decoder=decoder,
                    joiner=joiner,
                    tokens=str(tokens),
                    num_threads=THREADS,
                    sample_rate=16000,
                    feature_dim=80,
                    decoding_method="greedy_search",
                    provider="cpu",
                    **endpoint_rules,
                )
                log.info("ASR ready: %s (fp32 fallback)", Path(encoder).name)
            else:
                log.error("ASR model files missing under %s — run scripts/setup-voice-lite.sh", ASR_DIR)
        if recognizer is not None:
            asr_backend = "sherpa"
    except Exception:
        log.exception("ASR model load failed")


def _kokoro_en_callable():
    """Lightweight English G2P for mixed zh/en sentences (no spacy/espeak).

    misaki's bundled gold/silver lexicons cover common words in the exact
    notation the Kokoro vocab expects; unknown words (acronyms like GPT)
    are spelled out letter by letter.
    """
    import importlib.resources
    import re

    from misaki import data

    lex = {}
    for name in ("us_silver.json", "us_gold.json"):
        with importlib.resources.open_text(data, name) as r:
            lex.update(json.load(r))
    letters = {
        "A": "eɪ", "B": "bi", "C": "si", "D": "di", "E": "i", "F": "ɛf",
        "G": "ʤi", "H": "eɪʧ", "I": "aɪ", "J": "ʤeɪ", "K": "keɪ", "L": "ɛl",
        "M": "ɛm", "N": "ɛn", "O": "oʊ", "P": "pi", "Q": "kju", "R": "ɑɹ",
        "S": "ɛs", "T": "ti", "U": "ju", "V": "vi", "W": "dʌbᵊlju",
        "X": "ɛks", "Y": "waɪ", "Z": "zi",
    }

    def word_ps(w):
        e = lex.get(w.lower())
        if isinstance(e, dict):  # POS-tagged entries: take the default
            e = e.get("DEFAULT") or next(iter(e.values()), None)
        if isinstance(e, str) and e:
            return e
        return " ".join(letters[c] for c in w.upper() if c in letters)

    def en(text):
        return " ".join(word_ps(w) for w in re.findall(r"[A-Za-z]+", text))

    return en


def _load_qwen3_tts():
    """Qwen3-TTS-12Hz-1.7B-CustomVoice (8-bit MLX) — Apple Silicon primary TTS."""
    global mlx_tts, tts_backend
    if TTS_PREF in ("melo", "kokoro"):
        return
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        log.info("Qwen3-TTS skipped: MLX requires Apple Silicon")
        return
    if not (QWEN3_TTS_DIR / "config.json").exists():
        log.info("Qwen3-TTS model absent at %s — run scripts/setup-voice-lite.sh", QWEN3_TTS_DIR)
        return
    try:
        from mlx_audio.tts.utils import load_model

        model = load_model(str(QWEN3_TTS_DIR))
        mlx_tts = model
        # Warm Metal kernels so the first real sentence pays no compile cost.
        for _ in mlx_tts.generate(
            "你好。", voice=QWEN3_VOICE, instruct=QWEN3_INSTRUCT,
            temperature=QWEN3_TEMPERATURE, lang_code="auto",
        ):
            pass
        tts_backend = "qwen3"
        log.info("TTS ready: Qwen3-TTS-12Hz-1.7B-CustomVoice-8bit (MLX)")
    except Exception:
        mlx_tts = None
        log.exception("Qwen3-TTS load failed — falling back to Kokoro/melo TTS")


def _load_kokoro():
    """Kokoro-82M-v1.1-zh (MLX) — Apple Silicon only, natural zh timbre."""
    global mlx_tts, tts_backend
    if TTS_PREF == "melo":
        return
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        log.info("Kokoro TTS skipped: MLX requires Apple Silicon")
        return
    if not (KOKORO_DIR / "config.json").exists():
        log.info("Kokoro model absent at %s — run scripts/setup-voice-lite.sh", KOKORO_DIR)
        return
    try:
        import mlx.core as mx
        from mlx.utils import tree_flatten
        from mlx_audio.tts.models.kokoro import Model, ModelConfig
        from misaki import zh
        from safetensors.numpy import save_file

        # The zh voice packs ship as .npy; mlx-audio reads voices/{name}.safetensors.
        needed = set(KOKORO_VOICES)
        if TTS_VOICE_PIN:
            needed.add(TTS_VOICE_PIN)
        for name in sorted(needed):
            npy = KOKORO_DIR / "voices" / f"{name}.npy"
            st = KOKORO_DIR / "voices" / f"{name}.safetensors"
            if npy.exists() and not st.exists():
                save_file({"voice": np.load(npy)}, str(st))
        cfg = json.loads((KOKORO_DIR / "config.json").read_text())
        cfg["model_path"] = str(KOKORO_DIR)
        model = Model(ModelConfig.from_dict(cfg))
        weights = model.sanitize(mx.load(str(KOKORO_DIR / "model.safetensors")))
        # This zh conversion stores conv weights in MLX (out,k,in) layout;
        # sanitize's square-kernel heuristic assumes torch layout and would
        # transpose them a second time. Undo exactly the shape-mismatching ones.
        params = dict(tree_flatten(model.parameters()))
        fixed = {}
        for k, v in weights.items():
            p = params.get(k)
            if (
                p is not None
                and p.shape != v.shape
                and v.ndim == 3
                and (v.shape[0], v.shape[2], v.shape[1]) == p.shape
            ):
                v = v.transpose(0, 2, 1)
            fixed[k] = v
        model.load_weights(list(fixed.items()), strict=True)
        # v1.1-zh tokenizes with the 1.1 bopomofo frontend; mlx-audio's default
        # legacy G2P emits IPA+tone-arrows the v1.1 vocab silently drops,
        # which garbles the speech. Verified via ASR round-trip (20/20 exact).
        pipe = model._get_pipeline("z")
        pipe.g2p = zh.ZHG2P(version="1.1", en_callable=_kokoro_en_callable())
        mlx_tts = model
        # Warm Metal kernels so the first real sentence pays no compile cost.
        for _ in mlx_tts.generate("你好。", voice=KOKORO_VOICES[0], lang_code="z"):
            pass
        tts_backend = "kokoro"
        log.info("TTS ready: Kokoro-82M-v1.1-zh (MLX)")
    except Exception:
        mlx_tts = None
        log.exception("Kokoro load failed — falling back to melo TTS")


def load_models():
    global vad_model_path, tts, tts_backend
    _load_qwen()
    if qwen_model is None:
        _load_sherpa_asr()
    if VAD_PATH.exists():
        vad_model_path = str(VAD_PATH)
    else:
        log.error("silero VAD missing: %s", VAD_PATH)
    _load_spk()
    _load_qwen3_tts()
    if mlx_tts is None:
        _load_kokoro()
    if mlx_tts is not None:
        return
    try:
        model = _pick([TTS_DIR / "model.onnx", TTS_DIR / "*.onnx"])
        if model and (TTS_DIR / "lexicon.txt").exists():
            fsts = ",".join(
                str(TTS_DIR / name)
                for name in ("date.fst", "number.fst", "phone.fst")
                if (TTS_DIR / name).exists()
            )
            tts = sherpa_onnx.OfflineTts(
                sherpa_onnx.OfflineTtsConfig(
                    model=sherpa_onnx.OfflineTtsModelConfig(
                        vits=sherpa_onnx.OfflineTtsVitsModelConfig(
                            model=model,
                            lexicon=str(TTS_DIR / "lexicon.txt"),
                            tokens=str(TTS_DIR / "tokens.txt"),
                        ),
                        num_threads=THREADS,
                        provider="cpu",
                    ),
                    rule_fsts=fsts,
                    max_num_sentences=1,
                )
            )
            log.info("TTS ready: %s (%d speakers)", Path(model).name, tts.num_speakers)
            tts_backend = "melo"
        else:
            log.error("TTS model files missing under %s — run scripts/setup-voice-lite.sh", TTS_DIR)
    except Exception:
        log.exception("TTS model load failed")


def _load_spk():
    """3D-Speaker CAM++ zh — optional voiceprint embedding extractor."""
    global spk_extractor
    model = SPK_DIR / "model.onnx"
    if not model.exists():
        log.info("Voiceprint model absent at %s — run scripts/setup-voice-lite.sh", SPK_DIR)
        return
    try:
        spk_extractor = sherpa_onnx.SpeakerEmbeddingExtractor(
            sherpa_onnx.SpeakerEmbeddingExtractorConfig(
                model=str(model), num_threads=THREADS, provider="cpu"
            )
        )
        log.info("Voiceprint ready: CAM++ zh (%d-dim)", spk_extractor.dim)
    except Exception:
        spk_extractor = None
        log.exception("Voiceprint model load failed — gate disabled (fail-open)")


def _spk_embed_sync(audio: np.ndarray):
    """L2-normalized speaker embedding, or None when unavailable/too short."""
    if spk_extractor is None or len(audio) < 4800:  # <0.3 s: no discriminative power
        return None
    try:
        s = spk_extractor.create_stream()
        s.accept_waveform(16000, audio.astype(np.float32))
        if not spk_extractor.is_ready(s):
            return None
        emb = np.asarray(spk_extractor.compute(s), dtype=np.float32)
        n = float(np.linalg.norm(emb))
        if n < 1e-6:
            return None
        return emb / n
    except Exception:
        log.exception("Voiceprint embed failed")
        return None


async def spk_embed_b64(audio: np.ndarray):
    """Embedding as base64 float32 (~1 KB) for the final event's "spk" field."""
    emb = await asyncio.get_running_loop().run_in_executor(spk_executor, _spk_embed_sync, audio)
    if emb is None:
        return None
    return base64.b64encode(emb.tobytes()).decode()


@asynccontextmanager
async def lifespan(app: FastAPI):
    load_models()
    yield


app = FastAPI(lifespan=lifespan)


@app.get("/health")
async def health():
    return {
        "status": "ok",
        "asr": qwen_model is not None or recognizer is not None,
        "asr_backend": asr_backend,
        "tts": tts is not None or mlx_tts is not None,
        "tts_backend": tts_backend,
        "aec": AEC_ENABLED,
        "spk": spk_extractor is not None,
    }


@app.post("/embed")
async def embed(body: dict):
    """Voiceprint enrollment helper: base64 16 kHz s16le → embedding list."""
    if spk_extractor is None:
        return JSONResponse(status_code=503, content={"error": "voiceprint model not loaded"})
    try:
        raw = base64.b64decode(body.get("audio") or "", validate=True)
        audio = np.frombuffer(raw, dtype=np.int16).astype(np.float32) / 32768.0
    except Exception:
        return JSONResponse(status_code=400, content={"error": "audio must be base64 16k s16le"})
    emb = await asyncio.get_running_loop().run_in_executor(spk_executor, _spk_embed_sync, audio)
    if emb is None:
        return JSONResponse(status_code=422, content={"error": "audio too short or embedding failed"})
    return {"embedding": emb.tolist()}


@app.websocket("/asr")
async def asr_ws(ws: WebSocket):
    await ws.accept()
    if (qwen_model is None and recognizer is None) or vad_model_path is None:
        await ws.send_json({"type": "error", "message": "local ASR model not loaded"})
        await ws.close(code=1011)
        return
    # sherpa-onnx 2.x exposes the low-level window classifier; hysteresis
    # (min speech / min silence runs) turns it into start/stop edges, the
    # same role the cloud server_vad plays for barge-in.
    vad = sherpa_onnx.VadModel.create(
        sherpa_onnx.VadModelConfig(
            silero_vad=sherpa_onnx.SileroVadModelConfig(
                model=vad_model_path,
                threshold=0.5,
                min_silence_duration=0.3,
                min_speech_duration=0.15,
                window_size=512,
            ),
            sample_rate=16000,
            num_threads=1,
        )
    )
    await ws.send_json({"type": "ready"})
    aec = EchoCanceller(echo_ref) if echo_ref is not None else None
    try:
        if qwen_model is not None:
            await _asr_qwen(ws, vad, aec)
        else:
            await _asr_sherpa(ws, vad, aec)
    except WebSocketDisconnect:
        pass
    except Exception as e:
        log.exception("ASR session failed")
        try:
            await ws.send_json({"type": "error", "message": str(e)})
        except Exception:
            pass


async def _asr_sherpa(ws: WebSocket, vad, aec=None):
    """Streaming sherpa-onnx path: partials per decode, finals on endpoint."""
    window = vad.window_size()
    # With AEC on, the first ~0.25 s of echo can leak before the delay lock;
    # a 0.25 s onset hysteresis keeps that leak from triggering barge-in.
    need_speech = max(1, -(-int((0.25 if aec is not None else 0.15) * 16000) // window))
    need_silence = max(1, int(0.3 * 16000 / window))
    speech_run = 0
    silence_run = 0
    vad_buf = np.zeros(0, dtype=np.float32)
    stream = recognizer.create_stream()
    in_speech = False
    last_partial = ""
    seg_audio = []  # post-AEC samples of the current utterance, for voiceprint
    while True:
        msg = await ws.receive()
        if msg["type"] == "websocket.disconnect":
            break
        data = msg.get("bytes")
        if not data:
            continue
        samples = np.frombuffer(data, dtype=np.int16).astype(np.float32) / 32768.0
        if aec is not None:
            samples = aec.process(samples)
            if aec.echo_dominant:
                samples = np.zeros_like(samples)
        # VAD drives barge-in (speech_started), mirroring cloud server_vad.
        vad_buf = np.concatenate([vad_buf, samples])
        while len(vad_buf) >= window:
            chunk = vad_buf[:window]
            vad_buf = vad_buf[window:]
            if vad.is_speech(chunk):
                speech_run += 1
                silence_run = 0
            else:
                silence_run += 1
                speech_run = 0
            if not in_speech and speech_run >= need_speech:
                in_speech = True
                speech_run = 0
                await ws.send_json({"type": "speech_started"})
            elif in_speech and silence_run >= need_silence:
                in_speech = False
                silence_run = 0
                await ws.send_json({"type": "speech_stopped"})
        seg_audio.append(samples)
        if sum(len(s) for s in seg_audio) > QWEN_MAX_SEG:
            # Long silence between endpoints must not grow the buffer forever.
            seg_audio = [np.concatenate(seg_audio)[-QWEN_MAX_SEG:]]
        # Streaming transcription with endpoint-based finals.
        stream.accept_waveform(16000, samples)
        while recognizer.is_ready(stream):
            recognizer.decode_stream(stream)
        text = recognizer.get_result(stream)
        if text != last_partial:
            last_partial = text
            if text:
                await ws.send_json({"type": "partial", "text": text, "stash": ""})
        if recognizer.is_endpoint(stream):
            if text.strip():
                ev = {"type": "final", "text": text.strip()}
                spk = await spk_embed_b64(np.concatenate(seg_audio))
                if spk:
                    ev["spk"] = spk
                await ws.send_json(ev)
            recognizer.reset(stream)
            last_partial = ""
            seg_audio = []


# Qwen3-ASR transcribes whole utterances, so silero VAD doubles as the
# segmenter: capture from speech onset (with pre-roll) until 0.7 s of
# trailing silence — the endpoint feel of cloud server_vad / paraformer
# rule2. The 0.3 s speech_stopped edge is unchanged for barge-in.
QWEN_PRE_ROLL = int(0.32 * 16000)
QWEN_END_SILENCE = 0.7
QWEN_MAX_SEG = 30 * 16000  # force a final on marathon utterances
QWEN_PARTIAL_EVERY = 1.0 * 16000  # samples of growth between partial jobs


def _qwen_transcribe(audio: np.ndarray) -> str:
    with mlx_lock:
        out = qwen_model.generate(audio, verbose=False)
    return (out.text or "").strip()


async def _asr_qwen(ws: WebSocket, vad, aec=None):
    """VAD-segmented Qwen3-ASR: finals per utterance, throttled partials."""
    window = vad.window_size()
    need_speech = max(1, -(-int((0.25 if aec is not None else 0.15) * 16000) // window))
    need_silence = max(1, int(0.3 * 16000 / window))
    need_end = max(1, int(QWEN_END_SILENCE * 16000 / window))
    loop = asyncio.get_running_loop()
    speech_run = 0
    silence_run = 0
    vad_buf = np.zeros(0, dtype=np.float32)
    in_speech = False
    capturing = False
    pre_buf = np.zeros(0, dtype=np.float32)
    seg = []
    seg_len = 0
    gen = 0  # segment generation; stale partials are dropped
    inflight = 0
    last_partial = ""
    partial_mark = 0
    closed = False
    jobs = set()

    async def run_job(audio, job_gen, kind):
        nonlocal inflight, last_partial
        inflight += 1
        try:
            text = await loop.run_in_executor(asr_executor, _qwen_transcribe, audio)
        except Exception:
            log.exception("Qwen3-ASR transcribe failed")
            return
        finally:
            inflight -= 1
        if closed:
            return
        if kind == "final":
            if text:
                ev = {"type": "final", "text": text}
                spk = await spk_embed_b64(audio)
                if spk:
                    ev["spk"] = spk
                await ws.send_json(ev)
        elif job_gen == gen and capturing and text and text != last_partial:
            last_partial = text
            await ws.send_json({"type": "partial", "text": text, "stash": ""})

    def submit(audio, job_gen, kind):
        task = asyncio.create_task(run_job(audio, job_gen, kind))
        jobs.add(task)
        task.add_done_callback(jobs.discard)

    def flush():
        nonlocal capturing, seg, seg_len, gen, last_partial, partial_mark
        audio = np.concatenate(seg) if seg else np.zeros(0, dtype=np.float32)
        gen += 1
        capturing = False
        seg = []
        seg_len = 0
        last_partial = ""
        partial_mark = 0
        if len(audio) >= 1600:  # >=100 ms; ignore VAD blips
            submit(audio, gen, "final")

    try:
        while True:
            msg = await ws.receive()
            if msg["type"] == "websocket.disconnect":
                break
            data = msg.get("bytes")
            if not data:
                continue
            samples = np.frombuffer(data, dtype=np.int16).astype(np.float32) / 32768.0
            if aec is not None:
                samples = aec.process(samples)
                if aec.echo_dominant:
                    samples = np.zeros_like(samples)
            vad_buf = np.concatenate([vad_buf, samples])
            while len(vad_buf) >= window:
                chunk = vad_buf[:window]
                vad_buf = vad_buf[window:]
                if vad.is_speech(chunk):
                    speech_run += 1
                    silence_run = 0
                else:
                    silence_run += 1
                    speech_run = 0
                if not in_speech and speech_run >= need_speech:
                    in_speech = True
                    speech_run = 0
                    if not capturing:
                        capturing = True
                        seg = [pre_buf]
                        seg_len = len(pre_buf)
                        partial_mark = seg_len
                        pre_buf = np.zeros(0, dtype=np.float32)
                    await ws.send_json({"type": "speech_started"})
                elif in_speech and silence_run >= need_silence:
                    in_speech = False
                    await ws.send_json({"type": "speech_stopped"})
                # silence_run keeps counting past speech_stopped so the
                # utterance ends at 0.7 s, not 0.3 s + 0.7 s.
                if capturing and not in_speech and silence_run >= need_end:
                    flush()
            if capturing:
                seg.append(samples)
                seg_len += len(samples)
                if seg_len >= QWEN_MAX_SEG:
                    flush()
                    capturing = True  # seamless continuation of long speech
                elif inflight == 0 and seg_len - partial_mark >= QWEN_PARTIAL_EVERY:
                    partial_mark = seg_len
                    submit(np.concatenate(seg), gen, "partial")
            else:
                pre_buf = np.concatenate([pre_buf, samples])[-QWEN_PRE_ROLL:]
    finally:
        closed = True
        for task in jobs:
            task.cancel()


# Sentence-to-sentence loudness drifts with both VITS and Kokoro prosody;
# without normalization playback volume audibly jumps between sentences.
TARGET_RMS = 0.10  # ~-20 dBFS speech loudness, steady across sentences
PEAK_CEIL = 0.95


def _normalize_loudness(samples: np.ndarray, sr: int) -> np.ndarray:
    """RMS-normalize one sentence, cap peaks, fade edges to avoid clicks."""
    if len(samples) == 0:
        return samples
    peak = float(np.max(np.abs(samples)))
    if peak > 1e-4:
        # Measure loudness on voiced samples only — leading/trailing silence
        # must not dilute the RMS and make quiet sentences louder still.
        active = samples[np.abs(samples) > 0.05 * peak]
        rms = float(np.sqrt(np.mean(active * active)))
        if rms > 1e-6:
            samples = samples * (TARGET_RMS / rms)
        peak = float(np.max(np.abs(samples)))
        if peak > PEAK_CEIL:
            samples = samples * (PEAK_CEIL / peak)
    fade = min(int(0.005 * sr), len(samples) // 2)
    if fade > 0:
        ramp = np.linspace(0.0, 1.0, fade, dtype=np.float32)
        samples[:fade] *= ramp
        samples[-fade:] *= ramp[::-1]
    return samples


def _resample_to_24k(samples: np.ndarray, src_rate: int) -> bytes:
    if src_rate == TARGET_RATE:
        out = samples
    else:
        n_out = int(round(len(samples) * TARGET_RATE / src_rate))
        x_src = np.arange(len(samples), dtype=np.float64)
        x_dst = np.linspace(0, len(samples) - 1, n_out)
        out = np.interp(x_dst, x_src, samples)
    return np.clip(out * 32768.0, -32768, 32767).astype(np.int16).tobytes()


@app.websocket("/tts")
async def tts_ws(ws: WebSocket):
    await ws.accept()
    if tts is None and mlx_tts is None:
        await ws.send_json({"type": "error", "message": "local TTS model not loaded"})
        await ws.close(code=1011)
        return
    queue: asyncio.Queue = asyncio.Queue()
    state = {"voice": 0, "speed": 1.0}
    loop = asyncio.get_running_loop()

    def generate(text: str):
        if mlx_tts is not None:
            if tts_backend == "qwen3":
                # Pinned voice + style: ignore the gateway speaker id so the
                # broadcast stays one consistent persona.
                with mlx_lock:
                    for attempt in range(2):
                        parts = [
                            np.asarray(r.audio, dtype=np.float32)
                            for r in mlx_tts.generate(
                                text, voice=QWEN3_VOICE, instruct=QWEN3_INSTRUCT,
                                temperature=QWEN3_TEMPERATURE,
                                speed=state["speed"], lang_code="auto",
                            )
                        ]
                        samples = np.concatenate(parts) if parts else np.zeros(0, dtype=np.float32)
                        # Rare sampling fluke: empty/near-silent output. Retry once.
                        if len(samples) >= 2400 and float(np.max(np.abs(samples))) > 1e-3:
                            break
                        log.warning("Qwen3-TTS produced empty audio (attempt %d) — retrying", attempt + 1)
                return samples, mlx_tts.sample_rate
            voice = KOKORO_VOICE
            with mlx_lock:
                parts = [
                    np.asarray(r.audio, dtype=np.float32)
                    for r in mlx_tts.generate(
                        text, voice=voice, speed=state["speed"], lang_code="z"
                    )
                ]
            return np.concatenate(parts), mlx_tts.sample_rate
        with tts_lock:
            # melo fallback also stays on one fixed speaker for consistency.
            audio = tts.generate(text, sid=0, speed=state["speed"])
        return np.asarray(audio.samples, dtype=np.float32), audio.sample_rate

    async def worker():
        # Sentence-level streaming: synthesize each queued sentence and push
        # its PCM immediately, so playback starts after the first sentence.
        while True:
            item = await queue.get()
            if item is None:
                await ws.send_json({"type": "done"})
                return
            samples, sr = await loop.run_in_executor(None, generate, item)
            samples = _normalize_loudness(samples, sr)
            pcm = _resample_to_24k(samples, sr)
            # A1: remember exactly what the client is about to play so the
            # mic path can cancel it coming back through the speakers.
            if echo_ref is not None:
                echo_ref.push(pcm)
            for i in range(0, len(pcm), FRAME_BYTES):
                await ws.send_bytes(pcm[i : i + FRAME_BYTES])

    task = asyncio.create_task(worker())
    try:
        while True:
            msg = await ws.receive()
            if msg["type"] == "websocket.disconnect":
                break
            raw = msg.get("text")
            if not raw:
                continue
            v = json.loads(raw)
            ty = v.get("type")
            if ty == "start":
                try:
                    state["voice"] = int(v.get("voice", 0))
                except (TypeError, ValueError):
                    state["voice"] = 0
                state["speed"] = float(v.get("speed", 1.0))
            elif ty == "text":
                text = (v.get("text") or "").strip()
                if text:
                    await queue.put(text)
            elif ty == "finish":
                await queue.put(None)
    except WebSocketDisconnect:
        pass
    except Exception as e:
        log.exception("TTS session failed")
        try:
            await ws.send_json({"type": "error", "message": str(e)})
        except Exception:
            pass
    finally:
        # Barge-in = the gateway drops the connection; stop synthesizing.
        task.cancel()


if __name__ == "__main__":
    uvicorn.run(app, host=HOST, port=PORT, log_level="info")