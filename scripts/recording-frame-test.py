"""The frame around what is recorded: place, state, and disappearing. Following a window is
tested by the unit tests of boundary.rs.

Usage: recording-frame-test.py <stillpoint.exe> <recprobe.exe> <output folder>

Runs on a separate, invisible desktop with the probe's synthetic windows. The screen is never
read; the "screen" of an area recording is a synthetic window too (SYNTHETIC_DESKTOP_TEST_ENV).
"""
import ctypes as C, ctypes.wintypes as W, json, msvcrt, os, subprocess as sp, sys, threading, time
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True)
H=W.HANDLE
u.CreateDesktopW.restype=H; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]
u.SetThreadDesktop.argtypes=[H]; u.FindWindowExW.restype=W.HWND; u.FindWindowExW.argtypes=[W.HWND,W.HWND,W.LPCWSTR,W.LPCWSTR]
u.GetWindowLongW.argtypes=[W.HWND,C.c_int]; u.SendMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]; u.PostMessageW.argtypes=u.SendMessageW.argtypes
for f in (u.GetWindowRect,u.GetWindowDisplayAffinity,u.GetWindowThreadProcessId): f.argtypes=[W.HWND,C.c_void_p]
u.GetWindowTextW.argtypes=[W.HWND,W.LPWSTR,C.c_int]
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
NAME="StillpointFrameTest%d"%os.getpid(); DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None)
assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
EXE,PROBE,OUT=[os.path.abspath(a) for a in sys.argv[1:4]]; os.makedirs(OUT,exist_ok=True)
SW,SH=u.GetSystemMetrics(0),u.GetSystemMetrics(1); T=max(2,round(2*u.GetDpiForSystem()/96))
results=[]; BLUE,RED,AMBER="Preparing to record","Recording","Recording paused"
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" and not ok else ""),flush=True)
def until(f,secs=5):
    end=time.time()+secs
    while time.time()<end:
        v=f()
        if v: return v
        time.sleep(.01)
class SI(C.Structure): _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",H),("o",H),("e",H)]
class PI(C.Structure): _fields_=[("p",H),("t",H),("pid",W.DWORD),("tid",W.DWORD)]
u.GetThreadDesktop.restype=H; u.GetUserObjectInformationW.argtypes=[H,C.c_int,C.c_void_p,W.DWORD,C.c_void_p]
k.WaitForSingleObject.argtypes=[H,W.DWORD]; k.TerminateProcess.argtypes=[H,W.UINT]
def desktop_of(tid): b=C.create_unicode_buffer(200); u.GetUserObjectInformationW(u.GetThreadDesktop(tid),2,b,400,None); return b.value
class popen:
    """subprocess.Popen cannot name a desktop: its children would open on the user's."""
    def __init__(s,args,env=None):
        (ir,iw),(or_,ow)=os.pipe(),os.pipe(); hs=[msvcrt.get_osfhandle(x) for x in (ir,ow)]
        for x in (ir,ow): os.set_inheritable(x,True)
        si=SI(cb=C.sizeof(SI),desk=NAME,flags=0x100,i=hs[0],o=hs[1],e=hs[1]); pi=PI()
        block=C.create_unicode_buffer("".join(f"{a}={b}\0" for a,b in (env or os.environ).items())+"\0")
        assert k.CreateProcessW(None,C.create_unicode_buffer(sp.list2cmdline(args)),None,None,True,0x08000400,block,None,C.byref(si),C.byref(pi)),C.get_last_error()
        os.close(ir); os.close(ow); s.h,s.pid,s.tid=pi.p,pi.pid,pi.tid
        s.stdin,s.stdout=os.fdopen(iw,"w",encoding="utf-8"),os.fdopen(or_,encoding="utf-8")
    def on_hidden_desktop(s):
        """Stops everything rather than show a test to the user."""
        if desktop_of(s.tid)!=NAME: s.kill(); sys.exit(f"not on the test's desktop but on {desktop_of(s.tid)!r}: stopped")
    def poll(s): return None if k.WaitForSingleObject(s.h,0)==258 else 0
    def wait(s,secs): assert k.WaitForSingleObject(s.h,secs*1000)==0
    def kill(s): k.TerminateProcess(s.h,1)
def rect(h): r=W.RECT(); u.GetWindowRect(h,C.byref(r)); return (r.left,r.top,r.right,r.bottom)
class Scene:
    """Stays where the probe puts it: beyond every monitor. Windows does not draw, and so cannot
    capture, what is on an invisible desktop, so this one window is on the user's desktop."""
    def __init__(s,w,h): s.p=sp.Popen([PROBE,"scene","--w",str(w),"--h",str(h),"--secs","100"],stdin=sp.PIPE,stdout=sp.PIPE,text=True); s.h=int(s.p.stdout.readline())
    def close(s): s.p.stdin.close(); s.p.wait(20)
class Rec:
    def __init__(s,env=None):
        s.p=popen([EXE,"--recorder"],env=dict(os.environ,**(env or {}))); s.ev=[]; threading.Thread(target=s.read,daemon=True).start()
        assert until(lambda: s.has("ready"),20); s.p.on_hidden_desktop()
    def read(s):
        for l in s.p.stdout: s.ev.append(json.loads(l))
    def has(s,*n): return [e for e in list(s.ev) if e["event"] in n]
    def send(s,cmd,**m): s.p.stdin.write(json.dumps({"cmd":cmd,**m})+"\n"); s.p.stdin.flush()
    def start(s,stem,target,box,**m):
        l,t,r,b=box; s.send("start",job=dict(target=target|dict(bounds=dict(left=l,top=t,right=r,bottom=b)),
          options=dict(quality="small",format="compatible",fps=30,show_pointer=False,allow_software=False),directory=OUT,stem=stem,
          journal=os.path.join(OUT,stem+".journal.json"),max_minutes=1,reserve_mb=1024)|m)
    def sides(s):
        out,h=[],None
        while h:=u.FindWindowExW(None,h,"StillpointRecordingFrameClass",None):
            pid=W.DWORD(); u.GetWindowThreadProcessId(h,C.byref(pid))
            if pid.value==s.p.pid: out.append(h)
        return out
    def frame(s):
        """Outer and inner rectangle of the frame as shown now, or None."""
        r=[rect(h) for h in s.sides() if u.IsWindowVisible(h)]
        if len(r)!=4: return None
        o=(min(a[0] for a in r),min(a[1] for a in r),max(a[2] for a in r),max(a[3] for a in r))
        area=sum((a[2]-a[0])*(a[3]-a[1]) for a in r); w,h=o[2]-o[0],o[3]-o[1]
        return o if area==w*h-(w-2*T)*(h-2*T) else ("not joined",r)
    def state(s):
        """The colour follows from the state (tested in boundary.rs). Windows shows it to nobody else."""
        b,out=C.create_unicode_buffer(60),set()
        for h in s.sides(): u.GetWindowTextW(h,b,60); out.add(b.value)
        return out
    def shows(s,state,box,secs=5): return bool(until(lambda: s.frame()==box and s.state()=={state},secs))
    def end(s,cmd="stop"):
        if cmd: s.send(cmd)
        gone=until(lambda: not any(u.IsWindowVisible(h) for h in s.sides()),1); done=until(lambda: s.has("finished","discarded","failed"),20); return gone,done and done[0]["event"]
def around(b): return (b[0]-T,b[1]-T,b[2]+T,b[3]+T)
screen=Scene(SW,SH); AREA=dict(STILLPOINT_TEST_SYNTHETIC_DESKTOP=str(screen.h)); region=dict(kind="region")
try:
    box=(300,200,1500,1000); r=Rec(AREA); seen=[]; t=time.time(); r.start("area",region,box)
    until(lambda: r.sides() and any(u.IsWindowVisible(h) for h in r.sides()) and seen.append(time.time()-t) is None,5)
    first=set() if r.has("started") else r.state(); check("area: the blue frame is there before the recording starts",seen and first=={BLUE},(seen,first))
    print(f"      the frame appears {seen[0]*1000:.0f} ms after the selection is confirmed" if seen else "")
    check("area: red, thin, and exactly around the area",until(lambda: r.has("started"),20) and r.shows(RED,around(box)),(r.frame(),r.state(),r.ev))
    aff=lambda h:(lambda v: u.GetWindowDisplayAffinity(h,C.byref(v)) and v.value==0x11)(W.DWORD())
    check("left out of captures",len(r.sides())==4 and all(aff(h) for h in r.sides()))
    check("never takes a click, the focus, or a place in Alt+Tab",all(u.GetWindowLongW(h,-20)&0x080800A0==0x080800A0 and u.SendMessageW(h,0x84,0,0)==-1 for h in r.sides()))
    r.send("pause"); check("amber while paused",r.shows(AMBER,around(box),1),r.state())
    r.send("resume"); check("red again",r.shows(RED,around(box),1),r.state())
    check("stop removes it at once, the file is saved",r.end()==(True,"finished"),r.ev)
    r=Rec(AREA); r.start("discard",region,box); until(lambda: r.has("started"),20); check("discard removes it",r.end("discard")==(True,"discarded"),r.ev)
    full=(0,0,SW,SH); r=Rec(AREA); r.start("full",region,full); check("whole screen: along the inside of its edges",until(lambda: r.has("started"),20) and r.shows(RED,full),r.frame())
    r.p.kill(); check("recorder killed: gone",until(lambda: not r.sides(),20))
    r=Rec(AREA); r.start("off",region,box,show_frame=False); until(lambda: r.has("started"),20); time.sleep(.3); check("switched off in Settings: no frame",not r.sides()); r.end()
    r=Rec(AREA); r.start("orphan",region,box); until(lambda: r.has("started"),20); r.p.stdin.close(); check("tray host gone: removed, the file is saved",r.end(None)==(True,"finished"))
    r=Rec(); r.start("bad",dict(kind="window",hwnd=1),box); check("failure before the start: removed",until(lambda: r.has("failed"),20) and until(lambda: not r.sides(),20))

finally:
    for n in list(globals().values()):
        if isinstance(n,(Rec,Scene)) and n.p.poll() is None: n.p.kill()
print(f"{sum(results)} of {len(results)} passed"); sys.exit(not all(results))
