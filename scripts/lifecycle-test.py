"""The record of starts and ends (lifecycle.json), with a real program.

    python scripts/lifecycle-test.py <folder with stillpoint.exe, made by build-release.ps1>

Works on a copy in a temporary folder and on a hidden desktop of its own. All shortcuts of the
copy are off, no key is sent, and nothing is captured. The running Stillpoint is not touched.
The crash is caused by a message with an invalid address; Windows' error report is off for it.
"""
import ctypes as C, ctypes.wintypes as W, json, os, re, shutil, subprocess as sp, sys, tempfile, time
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True)
u.CreateDesktopW.restype=W.HANDLE; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]
u.SetThreadDesktop.argtypes=[W.HANDLE]; u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]
u.GetWindowThreadProcessId.argtypes=[W.HWND,C.c_void_p]; k.TerminateProcess.argtypes=[W.HANDLE,W.UINT]
NAME="StillpointTest%d"%os.getpid()
DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None)
assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
k.SetErrorMode(3)  # inherited by the copies
os.environ.update(STILLPOINT_TEST_HIDDEN_DESKTOP=NAME,STILLPOINT_TEST_SYNTHETIC_DESKTOP="1")
CLOSE,ENDSESSION,COMMAND,CAPTURE_RESULT,EXIT=0x10,0x16,0x111,0x8002,1099

class SI(C.Structure):
    _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
def start(*args):
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI()
    assert k.CreateProcessW(None,C.create_unicode_buffer(sp.list2cmdline([EXE,*args])),None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
    started.append(pi); return pi
def alive(pi): return k.WaitForSingleObject(W.HANDLE(pi.p),0)==258
def until(f,secs=8):
    end=time.time()+secs
    while time.time()<end:
        if f(): return True
        time.sleep(.03)
    return bool(f())
def window(pi):
    found=[]
    @C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM)
    def each(h,_):
        p=W.DWORD(); c=C.create_unicode_buffer(200); u.GetWindowThreadProcessId(h,C.byref(p)); u.GetClassNameW(W.HWND(h),c,200)
        if p.value==pi.pid and c.value.startswith("StillpointTrayHostClass"): found.append(h)
        return True
    u.EnumDesktopWindows(W.HANDLE(DESK),each,0); return found[0] if found else None
def runs(): return json.load(open(FILE,encoding="utf-8"))["runs"]
def up():
    def ready():
        try: return window(pi) and json.load(open(STATUS,encoding="utf-8")).get("tray_pid")==pi.pid
        except (OSError,ValueError): return False # not there yet, or being replaced right now
    pi=start(); assert until(ready),"did not start"
    return pi
def send(pi,msg,w=0,l=0): u.PostMessageW(window(pi),msg,w,l)
results=[]; started=[]
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" else ""),flush=True)

root=tempfile.mkdtemp(prefix="stillpoint-lifecycle-"); data=os.path.join(root,"data"); os.makedirs(data)
shutil.copy2(os.path.join(sys.argv[1],"stillpoint.exe"),root); EXE=os.path.join(root,"stillpoint.exe"); open(os.path.join(root,"portable.txt"),"w").close()
FILE,STATUS,CONFIG=(os.path.join(data,f) for f in ("lifecycle.json","runtime_status.json","config.toml"))
open(CONFIG,"w").write("".join(f'{n} = ""\n' for n in ("quick_capture_hotkey","annotate_capture_hotkey","active_window_hotkey","repeat_region_hotkey","record_hotkey","repeat_recording_hotkey","scrolling_hotkey")))
try:
    p=up(); r=runs(); version=sp.run([EXE,"--version"],capture_output=True,text=True).stdout
    check("a start is recorded with version and process",len(r)==1 and r[0]["pid"]==p.pid and r[0]["version"] in version and "end" not in r[0],r[0]["version"])
    before=open(FILE,"rb").read(); stamp=os.stat(FILE).st_mtime_ns; second=start(); until(lambda: not alive(second)); time.sleep(3)
    check("a second start and idle time do not touch the record",open(FILE,"rb").read()==before and os.stat(FILE).st_mtime_ns==stamp and alive(p))
    def ends(name,act,reason,certainty="confirmed",**more):
        """Ends the running copy, then starts the next one, which must leave a confirmed end alone."""
        global p
        pid=p.pid; act(); assert until(lambda: not alive(p),10),"still running"
        now=runs()[-1].get("end"); p=up(); e=next(x for x in runs() if x["pid"]==pid)["end"]
        later=certainty=="inferred" or reason=="crash"
        check(name,e["reason"]==reason and e["certainty"]==certainty and (now is None if later else now==e) and all(re.fullmatch(v,str(e.get(n))) for n,v in more.items()),e)
    ends("Exit in the menu",lambda: send(p,COMMAND,EXIT),"exit_in_menu")
    ends("--quit",lambda: start("--quit"),"quit_command")
    for word,reason in (("update","quit_for_update"),("restart","quit_for_restart"),("rollback","quit_for_rollback"),("uninstall","quit_for_uninstall"),("deploy","quit_for_test_build")):
        ends("--quit --reason "+word,lambda: start("--quit","--reason",word),reason)
    ends("closed by another program",lambda: send(p,CLOSE),"close_request")
    for flag,reason in ((0x80000000,"sign_out"),(0,"shut_down_or_restart_of_windows"),(1,"closed_by_an_installer")):
        def session_ends(): send(p,ENDSESSION,1,flag); until(lambda: "end" in runs()[-1]); k.TerminateProcess(p.p,1)
        ends("Windows session ends: "+reason,session_ends,reason)
    send(p,ENDSESSION,0,0); time.sleep(.3); check("a cancelled sign-out is no end",alive(p) and "end" not in runs()[-1])
    ends("ended from outside",lambda: k.TerminateProcess(p.p,1),"ended_without_a_record","inferred",windows_restarted="False")
    ends("crash",lambda: send(p,CAPTURE_RESULT,0,16),"crash",code="0xc0000005",place=r"stillpoint\.exe\+0x[0-9a-f]+")
    check("the note of the crash is removed",not os.path.exists(os.path.join(data,"lifecycle.crash")))
    text=sp.run([EXE,"--history","--portable"],capture_output=True,text=True).stdout
    check("--history tells inferred from confirmed","ended without a record (inferred; time and cause unknown)" in text and "exit in menu\n" in text and "still running" in text)
    raw=open(FILE,encoding="utf-8").read()
    check("no paths, names, or user in the record",not any(x.lower() in raw.lower() for x in ("\\\\",":\\",os.environ["USERNAME"]+"\\","portable.txt",root)))
    k.TerminateProcess(p.p,1); until(lambda: not alive(p)); open(FILE,"w").write("{ damaged"); p=up()
    check("a damaged record starts afresh",len(runs())==1)
    send(p,COMMAND,EXIT); until(lambda: not alive(p)); os.remove(FILE); os.mkdir(FILE); p=up(); send(p,COMMAND,EXIT)
    check("a record that cannot be written prevents neither start nor end",until(lambda: not alive(p)))
    os.rmdir(FILE); json.dump({"runs":[dict(started="x",version="x",pid=i,unix=i,uptime=i,end=dict(certainty="confirmed",reason="x",at="x")) for i in range(60)]},open(FILE,"w")); p=up()
    check("twenty runs are kept",len(runs())==20 and os.path.getsize(FILE)<65536,os.path.getsize(FILE)); send(p,COMMAND,EXIT); until(lambda: not alive(p))
    c=open(CONFIG).read(); open(CONFIG,"w").write(c.replace('record_hotkey = ""','record_hotkey = "NoSuchKey"',1)); p=up(); check("a start with problems says which","a_shortcut_is_not_available" in runs()[-1].get("problems",[]),runs()[-1].get("problems"))
finally:
    for p in started:
        if alive(p): k.TerminateProcess(p.p,1)
    time.sleep(.3); shutil.rmtree(root,ignore_errors=True)
print(sum(results),"of",len(results),"passed"); sys.exit(not all(results))
