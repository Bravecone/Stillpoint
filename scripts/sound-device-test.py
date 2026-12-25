"""Two short recordings with the real sound output and microphone. Usage:

    python scripts/sound-device-test.py <stillpoint.exe> <recprobe.exe> <work folder> rehearse|real

"real" USES YOUR MICROPHONE: run it only on purpose. It plays a quiet tone and records whatever the
computer plays and the microphone hears, about 10 seconds each. Only numbers are printed: level,
timing, and gaps. The files are deleted at the end in every case. The picture shows only the
probe's own window outside every monitor.
"rehearse" does the same with the generated sound of the recorder and opens no device.
"""
import cmath, ctypes as C, json, os, statistics as st, subprocess as sp, sys, time

RATE, CLICK, HZ = 48000, 240, 2000  # A click is 5 ms of 2 kHz, every full second.


def player():
    """Plays quiet clicks on the standard output and reports when each one is heard (WASAPI)."""
    from uuid import UUID
    guid = lambda s: (C.c_ubyte * 16)(*UUID(s).bytes_le)
    ole = C.OleDLL("ole32"); ole.CoInitializeEx(None, 0)
    def call(obj, index, *args, types=()):
        table = C.cast(C.cast(obj, C.POINTER(C.c_void_p))[0], C.POINTER(C.c_void_p))
        return C.WINFUNCTYPE(C.HRESULT, C.c_void_p, *types)(table[index])(obj, *args)
    P, U, L = C.c_void_p, C.c_uint32, C.c_int64
    devices, device, client, render, clock = (P() for _ in range(5))
    ole.CoCreateInstance(guid("BCDE0395-E52F-467C-8E3D-C4579291692E"), None, 23, guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), C.byref(devices))
    call(devices, 4, 0, 0, C.byref(device), types=(C.c_int, C.c_int, P))
    call(device, 3, guid("1CB9AD4C-DBFA-4C32-B178-C2F568A703B2"), 23, None, C.byref(client), types=(P, U, P, P))
    fmt = (C.c_ubyte * 18).from_buffer_copy(b"".join(v.to_bytes(n, "little") for v, n in ((1, 2), (2, 2), (RATE, 4), (RATE * 4, 4), (4, 2), (16, 2), (0, 2))))
    call(client, 3, 0, 0x88000000, 2_000_000, 0, fmt, None, types=(C.c_int, U, L, L, P, P))
    size = U(); call(client, 4, C.byref(size), types=(P,))
    call(client, 14, guid("F294ACFC-3146-4483-A7BF-ADDCA7C260E2"), C.byref(render), types=(P, P))
    call(client, 14, guid("CD63314F-3FBA-4A1B-812C-EF96358728E7"), C.byref(clock), types=(P, P))
    freq = C.c_uint64(); call(clock, 3, C.byref(freq), types=(P,))
    wave = [round(500 * (cmath.exp(2j * cmath.pi * HZ * i / RATE)).imag) for i in range(CLICK)]  # -36 dB
    latency = L(); call(client, 5, C.byref(latency), types=(P,)); queue = []
    ticks = C.windll.kernel32.QueryPerformanceCounter; hz = L(); C.windll.kernel32.QueryPerformanceFrequency(C.byref(hz))
    def now(): v = L(); ticks(C.byref(v)); return v.value / hz.value
    done, seen, end = 0, [], time.time() + 20
    def fill():
        nonlocal done
        used = U(); call(client, 6, C.byref(used), types=(P,)); n = size.value - used.value
        if not n: return
        p = P(); call(render, 3, n, C.byref(p), types=(U, P)); out = (C.c_int16 * (n * 2)).from_address(p.value)
        for i in range(n):
            at = (done + i) % RATE; out[i * 2] = out[i * 2 + 1] = wave[at] if at < CLICK else 0
        call(render, 4, n, 0, types=(U, U)); done += n
        # The last frame written is heard after everything still waiting in the buffer.
        used = U(); call(client, 6, C.byref(used), types=(P,)); queue.append(now() + (used.value - done) / RATE)
    fill(); call(client, 10)
    import threading
    stop = threading.Event(); threading.Thread(target=lambda: (sys.stdin.read(), stop.set()), daemon=True).start()
    told = False
    while not stop.is_set() and time.time() < end:
        time.sleep(.02); fill()
        pos, qpc = C.c_uint64(), C.c_uint64(); call(clock, 4, C.byref(pos), C.byref(qpc), types=(P, P))
        if pos.value: seen.append(qpc.value / 1e7 - pos.value / freq.value)
        if len(seen) == 10 and not told: told = True; print("ready", flush=True)
    call(client, 11)
    # Frame 0 is heard at this time; a click follows every second.
    print(json.dumps(dict(start=st.median(seen[5:]), spread_ms=(max(seen[5:]) - min(seen[5:])) * 1000, latency_ms=latency.value / 1e4, clock_against_buffer_ms=(st.median(seen[5:]) - st.median(queue[5:])) * 1000)), flush=True)


if sys.argv[1:] == ["--player"]:
    player(); sys.exit()

EXE, PROBE, WORK, HOW = sys.argv[1:5]
assert HOW in ("rehearse", "real")
sys.argv = ["x", EXE, PROBE, WORK, "none"]
exec(compile(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "recording-tests.py"), encoding="utf-8").read(), "recording-tests", "exec"))
REAL = HOW == "real"
if REAL:
    # Without this variable, and only then, the recorder opens real devices.
    os.environ.pop("STILLPOINT_TEST_SYNTHETIC_DESKTOP", None)
    class sp_real:  # The shared Recorder always sets it, so it is taken out again here.
        def __getattr__(self, n): return getattr(sp_original, n)
        def Popen(self, *a, env=None, **k):
            if env: env = {x: y for x, y in env.items() if not x.startswith("STILLPOINT_TEST")}
            return sp_original.Popen(*a, env=env, **k)
    sp_original, sp = sp, sp_real()


def channel(path):
    raw = sp.run(["ffmpeg", "-v", "error", "-i", path, "-map", "a:0", "-ac", "1", "-ar", str(RATE), "-f", "s16le", "-"], capture_output=True).stdout
    return memoryview(raw[:len(raw) // 2 * 2]).cast("h")


def numbers(v):
    body = v[RATE // 2:-RATE // 5]; run = longest = 0
    for x in body:
        run = run + 1 if x == 0 else 0; longest = max(longest, run)
    db = lambda x: round(20 * cmath.log10(max(x, .5) / 32768).real, 1)
    return dict(seconds=round(len(v) / RATE, 2), peak_db=db(max(map(abs, body))), average_db=db((sum(x * x for x in body) / len(body)) ** .5), longest_exact_silence_ms=round(longest / 48, 1))


def tone_near(v, second):
    """Where a click begins within 0.3 s of a place, and how clearly it stands out."""
    a, b = max(0, int((second - .3) * RATE)), min(len(v), int((second + .3) * RATE) + CLICK)
    sums = [0j]
    for i in range(a, b): sums.append(sums[-1] + v[i] * cmath.exp(-2j * cmath.pi * HZ * (i % 24) / RATE))
    power = [abs(sums[i + CLICK] - sums[i]) for i in range(len(sums) - CLICK)]
    at = max(range(len(power)), key=power.__getitem__)
    return (a + at) / RATE, power[at] / (st.median(power) + 1)


def record(name, options, tone):
    play = None
    with Scene(1280, 720, 40) as s:
        try:
            if tone and REAL:
                play = sp.Popen([sys.executable, os.path.abspath(__file__), "--player"], stdin=sp.PIPE, stdout=sp.PIPE, text=True)
                if play.stdout.readline().strip() != "ready": raise RuntimeError("the tone could not be played; nothing was recorded")
            r = Recorder(); r.wait("ready"); a = r.start(s, name, options)
            if a["event"] != "started": return check(name, False, a)
            time.sleep(9); f = r.end()
        finally:
            if play:
                try: heard = json.loads(play.communicate("", timeout=5)[0])
                except (ValueError, sp.TimeoutExpired): heard = None; play.kill()
    if f["event"] != "finished": return check(name, False, f)
    facts = json.load(open(os.path.join(DIR, "last_recording.json")))["sound"][0]; print("      delivery:", facts, flush=True)
    path, warned = f["file"]["path"], [e["message"] for e in r.seen if e["event"] == "warning"]
    kinds = sp.run(["ffprobe", "-v", "error", "-show_entries", "stream=codec_name", "-of", "csv=p=0", path], capture_output=True, text=True).stdout.split()
    if kinds != ["h264", "aac"]: return check(name, False, (kinds, warned))
    v = channel(path); n = numbers(v) | dict(video_s=round(f["file"]["seconds"], 2), warnings=warned, note=f["file"]["note"])
    whole = abs(n["seconds"] - n["video_s"]) < .1 and not warned and not n["note"]
    check(f"{name}: sound as long as the picture, no warning", whole, n)
    check(f"{name}: not silent", n["peak_db"] > -80)
    if not tone:
        check(f"{name}: there from the start", quiet_start(path) < 150, f"{quiet_start(path):.0f} ms")
        return check(f"{name}: no gaps", facts["gaps"] == 0 and abs(facts["missing_ms"]) < 40)
    if REAL and not heard: return check(f"{name}: time of the tone", False, "the player gave no times")
    first = heard["start"] % 1 if REAL else 0.0
    s, t = stamps(path); known = [(x, y / 1e4) for y, x in zip(s, t) if y is not None]
    shift = st.median(y - x for x, y in known); wrap = 2 ** 32 / 1e4
    places = [k for k in (round(shift - first) + i + first - shift for i in range(12)) if .5 < k < n["seconds"] - .6]
    found = [(p,) + tone_near(v, p) for p in places]
    # The clock in the picture wraps after five days; whole wraps are no whole seconds.
    if REAL:
        turns = round((heard["start"] - shift) / wrap); first = (heard["start"] - turns * wrap) % 1
        places = [k for k in (round(shift - first) + i + first - shift for i in range(12)) if .5 < k < n["seconds"] - .6]
        found = [(p,) + tone_near(v, p) for p in places]
    clear = [x for x in found if x[2] > 8]; off = [(at - p) * 1000 for p, at, _ in clear]
    steps = [(b[1] - a[1]) - (b[0] - a[0]) for a, b in zip(clear, clear[1:])]
    detail = dict(clicks=f"{len(clear)} of {len(found)}", off_ms=[round(o, 1) for o in off], between_clicks_ms=round(max(map(abs, steps), default=0) * 1000, 2), clearness=[round(x[2]) for x in found])
    if REAL: detail |= {k: round(heard[k], 2) for k in ("spread_ms", "latency_ms", "clock_against_buffer_ms")}
    check(f"{name}: the tone is in step with the picture", len(clear) >= 6 and max(map(abs, off)) < 50, detail)
    check(f"{name}: evenly recorded", len(clear) >= 6 and max(map(abs, steps)) < .003)


try:
    record("system", dict(system_sound=True), True)
    record("microphone", dict(microphone=True), False)
finally:
    left = []
    for f in os.listdir(DIR):
        if f.endswith((".mp4", ".json")): os.remove(os.path.join(DIR, f))
    left = os.listdir(DIR)
    print("files left:", left)
print(f"{sum(results)} of {len(results)} passed"); sys.exit(0 if all(results) else 1)
