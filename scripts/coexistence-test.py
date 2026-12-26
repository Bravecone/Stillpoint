"""Two Stillpoint programs side by side: neither may end the other or touch its settings.

    python scripts/coexistence-test.py <folder of program A> <folder of program B> [channel of B]

With a channel, the scripts are tested too: those of this project and those of the installation.

Works on copies in a temporary folder and on a hidden desktop of its own. All shortcuts of the
copies are off, no key is sent, and nothing is captured. The running Stillpoint is not touched.
"""
import ctypes as C, ctypes.wintypes as W, hashlib, os, shutil, subprocess as sp, sys, tempfile, time, winreg
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True)
u.CreateDesktopW.restype=W.HANDLE; u.CreateDesktopW.argtypes=[W.LPCWSTR,C.c_void_p,C.c_void_p,W.DWORD,W.DWORD,C.c_void_p]
u.SetThreadDesktop.argtypes=[W.HANDLE]; u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]
u.GetWindowThreadProcessId.argtypes=[W.HWND,C.c_void_p]
k.TerminateProcess.argtypes=[W.HANDLE,W.UINT]
NAME="StillpointTest%d"%os.getpid()
DESK=u.CreateDesktopW(NAME,None,None,0,0x10000000,None)
assert DESK and u.SetThreadDesktop(DESK),C.get_last_error()
os.environ["STILLPOINT_TEST_HIDDEN_DESKTOP"]=NAME
os.environ["SLINT_BACKEND"]="software"

class SI(C.Structure):
    _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",C.c_void_p),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
def start(exe,*args):
    si=SI(cb=C.sizeof(SI),desk=NAME); pi=PI()
    assert k.CreateProcessW(None,C.create_unicode_buffer(sp.list2cmdline([exe,*args])),None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)),C.get_last_error()
    started.append(pi); return pi
def alive(pi): return k.WaitForSingleObject(W.HANDLE(pi.p),0)==258
def until(f,secs=8):
    end=time.time()+secs
    while time.time()<end:
        if f(): return True
        time.sleep(.05)
    return bool(f())
def windows(pid):
    """Visible or not, all top-level windows of a process on the test desktop."""
    found=[]
    @C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM)
    def each(h,_):
        p=W.DWORD(); u.GetWindowThreadProcessId(h,C.byref(p))
        if p.value==pid:
            c,t=C.create_unicode_buffer(200),C.create_unicode_buffer(200); u.GetClassNameW(W.HWND(h),c,200); u.GetWindowTextW(W.HWND(h),t,200)
            found.append((h,c.value,t.value))
        return True
    u.EnumDesktopWindows(W.HANDLE(DESK),each,0); return found
def ready(pi): return until(lambda: any(c.startswith("StillpointTrayHostClass") for _,c,_ in windows(pi.pid)))
def settings_window(pi): return next((h for h,_,t in windows(pi.pid) if t.endswith("Settings")),None)
def run_key():
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER,r"Software\Microsoft\Windows\CurrentVersion\Run") as key:
        return sorted(v[:2] for v in (winreg.EnumValue(key,i) for i in range(winreg.QueryInfoKey(key)[1])) if "tillpoint" in v[0])
def digest(folder):
    """Everything a program keeps, except the status and lifecycle files that it writes for itself."""
    return {os.path.relpath(os.path.join(r,f),folder):hashlib.sha256(open(os.path.join(r,f),"rb").read()).hexdigest() for r,_,fs in os.walk(folder) for f in fs if f not in ("runtime_status.json","lifecycle.json")}
results=[]; started=[]
def check(name,ok,detail=""): results.append(bool(ok)); print(("ok    " if ok else "FAIL  ")+name+(f"   {detail}" if detail!="" else ""),flush=True)

root=tempfile.mkdtemp(prefix="stillpoint-coexist-"); before=run_key(); live=os.path.join(os.environ["LOCALAPPDATA"],"Stillpoint","config.toml")
live_before=open(live,"rb").read() if os.path.exists(live) else None
OFF="".join(f'{n} = ""\n' for n in ("quick_capture_hotkey","annotate_capture_hotkey","active_window_hotkey","repeat_region_hotkey","record_hotkey","repeat_recording_hotkey","scrolling_hotkey"))
class Copy:
    def __init__(s,name,source,extra):
        s.name,s.dir=name,os.path.join(root,name); os.makedirs(os.path.join(s.dir,"data"))
        for f in ("stillpoint.exe","stillpoint-settings.exe"): shutil.copy2(os.path.join(source,f),s.dir)
        open(os.path.join(s.dir,"portable.txt"),"w").close()
        open(os.path.join(s.dir,"data","config.toml"),"w").write(OFF+extra)
        s.exe=os.path.join(s.dir,"stillpoint.exe"); s.set=os.path.join(s.dir,"stillpoint-settings.exe"); s.kept=digest(s.dir)
    def up(s): s.pi=start(s.exe); return ready(s.pi)
    def quit(s): start(s.exe,"--quit"); return until(lambda: not alive(s.pi),10)
    def intact(s): return alive(s.pi) and digest(s.dir)==s.kept
A=Copy("A",sys.argv[1],""); B=Copy("B",sys.argv[2],"")
try:
    for one,two in ((A,B),(B,A)):
        n=f"{one.name} running, "
        check(n+"starts",one.up())
        check(n+f"{two.name} starts beside it",two.up() and one.intact())
        again=start(two.exe); check(n+f"{two.name} started twice: the second one leaves",until(lambda: not alive(again),12) and two.intact() and one.intact())
        s=start(two.set); shown=until(lambda: settings_window(s)); check(n+f"Settings of {two.name} open",shown and one.intact())
        both=start(one.set); check(n+"both Settings windows at the same time",until(lambda: settings_window(both)) and alive(s))
        for p in (s,both):
            if settings_window(p): u.PostMessageW(settings_window(p),0x10,0,0)
        check(n+"Settings closed again",until(lambda: not alive(s) and not alive(both)) and alive(one.pi) and alive(two.pi))
        check(n+f"{two.name} asked to quit: only {two.name} ends",two.quit() and one.intact())
        check(n+f"{two.name} starts again",two.up() and one.intact())
        k.TerminateProcess(two.pi.p,1); check(n+f"{two.name} ended by force: {one.name} stays",until(lambda: not alive(two.pi)) and not time.sleep(1.5) and one.intact())
        check(n+f"{two.name} starts after that",two.up() and one.intact())
        check(n+f"{one.name} asked to quit: only {one.name} ends",one.quit() and two.intact())
        check(n+"the other one can still be asked to quit",two.quit())
    if len(sys.argv)>3:
        channel=sys.argv[3]; A.up(); B.up()
        # The real way to end a program asks through Explorer, on the user's desktop. There it would
        # reach the running Stillpoint, so the test replaces it and proves that before going on.
        guard="function Start-OnUserDesktop { throw 'replaced by the test' }\nif ((Get-Command Start-OnUserDesktop).Definition -notmatch 'replaced by the test') { exit 99 }\n"
        def script(common,body):
            path=os.path.join(root,"step.ps1"); open(path,"w",encoding="utf-8").write(f"$ErrorActionPreference='Stop'\n. '{common}'\n{guard}{body}\n")
            r=sp.run(["pwsh","-NoProfile","-NonInteractive","-File",path],capture_output=True,text=True,creationflags=0x08000000); assert r.returncode==0,(r.returncode,r.stdout+r.stderr)
            return {int(x) for x in r.stdout.split() if x.isdigit()}
        ours=os.path.join(os.path.dirname(os.path.abspath(__file__)),"stillpoint-common.ps1")
        installed=os.path.join(os.environ["LOCALAPPDATA"],"Programs","Stillpoint","tools","stillpoint-common.ps1")
        a,b=A.pi.pid,B.pi.pid; ids="| ForEach-Object { $_.Id }"
        for name,common in (("scripts of this project",ours),("scripts of the installation",installed)):
            if os.path.exists(common):
                found=script(common,"Get-StillpointRunningProcesses "+ids); check(name+" do not count B as the everyday Stillpoint",a in found and b not in found)
        found=script(ours,f"Get-StillpointRunningProcesses -Channel '{channel}' "+ids); check("scripts find B by its channel, without A",b in found and a not in found)
        stop="$null = Stop-StillpointInstances -Under '%s' -GracefulWaitMs 200%s 6>$null"
        script(ours,stop%(root,f" -Channel '{channel}'")); check("stopping the test build leaves the everyday one",not alive(B.pi) and A.intact())
        B.up(); script(ours,stop%(root,"")); check("stopping the everyday one leaves the test build",not alive(A.pi) and B.intact())
        name=script(ours,f"if ((Get-StillpointDataDir -AppDir '{B.dir}') -eq '{B.dir}\\data') {{ 1 }}\nRemove-Item '{B.dir}\\portable.txt'\nif ((Get-StillpointDataDir -AppDir '{B.dir}') -eq \"$env:LOCALAPPDATA\\Stillpoint-{channel}\") {{ 2 }}")
        check("data folder of B is its own, portable or not",name=={1,2}); open(os.path.join(B.dir,"portable.txt"),"w").close()
        def refused(script_name,*args):
            r=sp.run(["pwsh","-NoProfile","-NonInteractive","-File",os.path.join(os.path.dirname(ours),script_name),*args],capture_output=True,text=True,creationflags=0x08000000); return r.returncode!=0 and "Nothing was changed" in r.stdout
        target=os.path.join(root,"target")
        check("a test build cannot be installed",refused("install.ps1","-SourceDir",sys.argv[2],"-IsolatedRoot",target) and not os.path.exists(os.path.join(target,"Local","Programs","Stillpoint","stillpoint.exe")))
        check("an everyday build cannot be a development deployment",refused("deploy-dev.ps1","-SourceDir",sys.argv[1],"-DeployDir",target,"-NoLaunch") and not os.path.exists(os.path.join(target,"stillpoint.exe")))
    check("settings of both copies unchanged",digest(A.dir)==A.kept and digest(B.dir)==B.kept)
    check("startup entries unchanged",run_key()==before)
    check("settings of the installed Stillpoint unchanged",(open(live,"rb").read() if os.path.exists(live) else None)==live_before)
finally:
    for p in started:
        if alive(p): k.TerminateProcess(p.p,1)
    time.sleep(.5); shutil.rmtree(root,ignore_errors=True)
print(sum(results),"of",len(results),"passed"); sys.exit(not all(results))
