"""Shortcut registration through the life of the tray host, without touching the user's desktop.

Usage: hotkey-tray-test.py <stillpoint.exe, an ordinary build without a channel> <new folder>

Runs a copy on an invisible desktop with its own settings and other shortcuts than the
installed one. Needs a build that knows STILLPOINT_TEST_SYNTHETIC_DESKTOP, so that the capture
it starts shows a colour gradient and never the screen. Which shortcuts Windows really delivers
over administrator windows is a separate test: hotkey-admin-test.py.
"""
import ctypes as C, ctypes.wintypes as W, json, os, shutil, sys, time
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True)
def sig(f,r,*t): f.restype=r; f.argtypes=list(t)
sig(u.CreateDesktopW,W.HANDLE,W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p); sig(u.SetThreadDesktop,W.BOOL,W.HANDLE); sig(u.FindWindowW,W.HWND,W.LPCWSTR,W.LPCWSTR)
sig(u.PostMessageW,W.BOOL,W.HWND,W.UINT,C.c_size_t,C.c_ssize_t); sig(u.SendMessageW,C.c_ssize_t,W.HWND,W.UINT,C.c_size_t,C.c_ssize_t); sig(u.IsWindowVisible,W.BOOL,W.HWND)
sig(u.RegisterHotKey,W.BOOL,W.HWND,C.c_int,W.UINT,W.UINT); sig(k.TerminateProcess,W.BOOL,W.HANDLE,W.UINT); sig(k.WaitForSingleObject,W.DWORD,W.HANDLE,W.DWORD)
class SI(C.Structure): _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
EXE,OUT=[os.path.abspath(a) for a in sys.argv[1:3]]; RUN=os.path.join(OUT,"run"); DATA=os.path.join(RUN,"data"); os.makedirs(DATA)
assert b"STILLPOINT_TEST_SYNTHETIC_DESKTOP" in open(EXE,"rb").read(),"this build would capture the real screen"
APP=shutil.copy(EXE,RUN); open(os.path.join(RUN,"portable.txt"),"w").close()
NAME="StillpointKeys%d"%os.getpid(); DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None); assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
os.environ.update(STILLPOINT_TEST_SYNTHETIC_DESKTOP="1",STILLPOINT_TEST_HIDDEN_DESKTOP=NAME)
CTRL_ALT,SHIFT,F7,F8=3,4,0x76,0x77; HOTKEY,CLOSE,RELOAD,SUSPEND,RESUME=0x312,0x10,0x800A,0x800C,0x800D
def config(**keys):
    keys={"quick_capture_hotkey":"F7","annotate_capture_hotkey":"Shift+F7","record_hotkey":"Ctrl+Alt+F8",**keys}
    with open(os.path.join(DATA,"config.toml"),"w") as f: f.write("".join(f'{a} = "{b}"\n' for a,b in keys.items())+"clipboard_enabled = false\nauto_save_enabled = false\n")
def until(f,secs=8):
    end=time.time()+secs
    while time.time()<end:
        v=f()
        if v: return v
        time.sleep(.03)
def tray(): return u.FindWindowW("StillpointTrayHostClass",None)
def status():
    try: return json.load(open(os.path.join(DATA,"runtime_status.json"),encoding="utf-8"))
    except (OSError,ValueError): return None
def start():
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI(); assert k.CreateProcessW(APP,None,None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
    if not until(lambda: tray() and (status() or {}).get("tray_pid")==pi.pid): k.TerminateProcess(pi.p,1); sys.exit("no tray host; is this a build with a channel?")
    return pi
def stop(pi): u.PostMessageW(tray(),CLOSE,0,0); return k.WaitForSingleObject(pi.p,8000)==0
def free(mods,vk):
    ok=bool(u.RegisterHotKey(None,9,mods|0x4000,vk)); ok and u.UnregisterHotKey(None,9); return ok
def slot(n): s=status()[n]; return s["state"]["kind"],s["normalized_display"]
def overlay(): h=u.FindWindowW("StillpointStage2OverlayClass",None); return h if h and u.IsWindowVisible(h) else None
OURS,OFF="registered_by_stillpoint",("disabled",""); SECOND=dict(quick_capture_admin_hotkey="Ctrl+Alt+F7",annotate_capture_admin_hotkey="Ctrl+Alt+Shift+F7"); results=[]
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" else ""),flush=True)
pi=None
try:
    chords=[(0,F7),(SHIFT,F7),(CTRL_ALT,F7),(CTRL_ALT|SHIFT,F7),(0,F8),(CTRL_ALT,F8)]; assert all(free(*c) for c in chords),"a test shortcut is taken by another program"
    config(); pi=start()
    check("the two normal shortcuts are held",(slot("quick"),slot("annotate"))==((OURS,"F7"),(OURS,"Shift+F7")))
    check("no second shortcut without the user's choice",slot("quick_admin")==slot("annotate_admin")==OFF and free(*chords[2]) and free(*chords[3]))
    config(**SECOND); u.SendMessageW(tray(),RELOAD,0,0)
    check("both second shortcuts, once set",(slot("quick_admin"),slot("annotate_admin"))==((OURS,"Ctrl+Alt+F7"),(OURS,"Ctrl+Alt+Shift+F7")),(slot("quick_admin"),slot("annotate_admin")))
    check("Windows has all four",not any(free(*c) for c in chords[:4])); check("nothing received yet",status()["last_hotkey"] is None)
    u.PostMessageW(tray(),HOTKEY,0x101,0); o=until(overlay); check("the second shortcut opens the capture",o)
    if o: u.PostMessageW(o,0x100,0x1B,0); until(lambda: not overlay())
    e=until(lambda: status() and status()["last_hotkey"]); check("it is recorded as received",e and e["what"]=="Ctrl+Alt+F7",e); check("no failure is recorded",status()["last_failure"] is None)
    u.SendMessageW(tray(),SUSPEND,0,0); check("all are released while Settings records a shortcut",all(free(*c) for c in chords[:4]))
    u.SendMessageW(tray(),RESUME,0,0); check("and taken again afterwards",not any(free(*c) for c in chords[:4]))
    config(active_window_hotkey="Ctrl+Alt+F7",**SECOND); u.SendMessageW(tray(),RELOAD,0,0)
    check("used twice: the main shortcut goes first, the second is reported",slot("active_window")[0]==OURS and slot("quick_admin")[0]=="duplicate_in_stillpoint",slot("quick_admin"))
    config(quick_capture_admin_hotkey="Ctrl+Alt+F8"); u.SendMessageW(tray(),RELOAD,0,0)
    check("same as the recording shortcut: recording keeps it, the second is reported",slot("record")==(OURS,"Ctrl+Alt+F8") and slot("quick_admin")[0]=="duplicate_in_stillpoint",slot("quick_admin"))
    config(); u.SendMessageW(tray(),RELOAD,0,0); check("clearing them releases them",slot("quick_admin")==OFF and free(*chords[2]) and free(*chords[3]) and not free(*chords[0]))
    config(**SECOND); check("it closes",stop(pi)); check("closing releases all",all(free(*c) for c in chords))
    u.RegisterHotKey(None,7,CTRL_ALT|0x4000,F7); pi=start(); check("second shortcut taken by another program: reported, the first still works",slot("quick_admin")[0]=="external_conflict" and slot("quick")[0]==OURS,slot("quick_admin")); stop(pi); u.UnregisterHotKey(None,7)
    u.RegisterHotKey(None,7,0x4000,F7); pi=start(); check("first shortcut taken: reported, the second still works",slot("quick")[0]=="external_conflict" and slot("quick_admin")[0]==OURS,slot("quick")); u.UnregisterHotKey(None,7)
    k.TerminateProcess(pi.p,1); k.WaitForSingleObject(pi.p,3000); check("after a crash all are free",until(lambda: all(free(*c) for c in chords[:4]),3))
    pi=start(); check("a restart takes all again",slot("quick_admin")[0]==OURS and not any(free(*c) for c in chords[:4])); stop(pi)
finally:
    if pi and k.WaitForSingleObject(pi.p,0)==258: k.TerminateProcess(pi.p,1)
print(f"{sum(results)} of {len(results)} passed"); sys.exit(not all(results))
