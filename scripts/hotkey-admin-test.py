"""What does a normal program receive while an administrator window has the focus?

Usage: hotkey-admin-test.py run <new folder> [--elevated | --dry]

Findings: docs/HOTKEYS.md. Compares global shortcuts, a keyboard hook, raw input, and the key
state. The screen changes to an empty test desktop for about 15 seconds and back. With
--elevated, Windows asks once for administrator rights; without it there is no administrator
window, and only the test itself is checked. --dry changes and sends nothing.

Rules: no key is ever sent to the user's desktop. Every press first checks
that the test desktop receives the input. PrintScreen and the Windows key are never sent, and a
shortcut only if this test holds it itself. The hook and raw input exist only on the test
desktop, look only at the simulated F22, and count it; nothing else is read or stored.
"""
import ctypes as C, ctypes.wintypes as W, json, os, subprocess, sys, time
u=C.WinDLL("user32",use_last_error=True); k=C.WinDLL("kernel32",use_last_error=True); s32=C.WinDLL("shell32",use_last_error=True)
P=C.c_void_p; SZ=C.c_size_t; LR=C.c_ssize_t; WNDPROC=C.WINFUNCTYPE(LR,W.HWND,W.UINT,SZ,LR); HOOKPROC=C.WINFUNCTYPE(LR,C.c_int,SZ,LR)
class WC(C.Structure): _fields_=[("style",W.UINT),("proc",WNDPROC),("ce",C.c_int),("we",C.c_int),("inst",P),("icon",P),("cur",P),("bg",P),("menu",W.LPCWSTR),("name",W.LPCWSTR)]
class KI(C.Structure): _fields_=[("type",W.DWORD),("_p",W.DWORD),("vk",W.WORD),("scan",W.WORD),("flags",W.DWORD),("time",W.DWORD),("extra",SZ),("pad",C.c_byte*8)]
class LL(C.Structure): _fields_=[("vk",W.DWORD),("scan",W.DWORD),("flags",W.DWORD),("time",W.DWORD),("extra",SZ)]
class RID(C.Structure): _fields_=[("page",W.USHORT),("usage",W.USHORT),("flags",W.DWORD),("hwnd",W.HWND)]
class RAW(C.Structure): _fields_=[("type",W.DWORD),("size",W.DWORD),("dev",P),("wp",SZ),("make",W.USHORT),("flags",W.USHORT),("res",W.USHORT),("vk",W.USHORT),("msg",W.UINT),("extra",W.ULONG)]
class SI(C.Structure): _fields_=[("cb",W.DWORD),("r",W.LPWSTR),("desk",W.LPWSTR),("title",W.LPWSTR)]+[(n,W.DWORD) for n in ("x","y","xs","ys","xc","yc","fill","flags")]+[("show",W.WORD),("cr2",W.WORD),("lp2",P),("i",W.HANDLE),("o",W.HANDLE),("e",W.HANDLE)]
class PI(C.Structure): _fields_=[("p",W.HANDLE),("t",W.HANDLE),("pid",W.DWORD),("tid",W.DWORD)]
def sig(f,r,*t): f.restype=r; f.argtypes=list(t)
sig(u.DefWindowProcW,LR,W.HWND,W.UINT,SZ,LR); sig(u.CreateWindowExW,W.HWND,W.DWORD,W.LPCWSTR,W.LPCWSTR,W.DWORD,C.c_int,C.c_int,C.c_int,C.c_int,P,P,P,P)
sig(u.RegisterHotKey,W.BOOL,W.HWND,C.c_int,W.UINT,W.UINT); sig(u.GetForegroundWindow,W.HWND); sig(u.SetForegroundWindow,W.BOOL,W.HWND); sig(u.FindWindowW,W.HWND,W.LPCWSTR,W.LPCWSTR); sig(u.SendInput,W.UINT,W.UINT,P,C.c_int)
sig(u.ShowWindow,W.BOOL,W.HWND,C.c_int); sig(u.GetAsyncKeyState,C.c_short,C.c_int); sig(u.RegisterRawInputDevices,W.BOOL,P,W.UINT,W.UINT); sig(u.GetRawInputData,W.UINT,P,W.UINT,P,P,W.UINT)
sig(u.SetWindowsHookExW,P,C.c_int,HOOKPROC,P,W.DWORD); sig(u.CallNextHookEx,LR,P,C.c_int,SZ,LR); sig(k.GetModuleHandleW,P,W.LPCWSTR)
sig(u.CreateDesktopW,W.HANDLE,W.LPCWSTR,P,P,W.DWORD,W.DWORD,P); sig(u.OpenDesktopW,W.HANDLE,W.LPCWSTR,W.DWORD,W.BOOL,W.DWORD); sig(u.SwitchDesktop,W.BOOL,W.HANDLE)
sig(u.OpenInputDesktop,W.HANDLE,W.DWORD,W.BOOL,W.DWORD); sig(u.CloseDesktop,W.BOOL,W.HANDLE); sig(u.GetUserObjectInformationW,W.BOOL,W.HANDLE,C.c_int,P,W.DWORD,P); sig(s32.ShellExecuteW,P,P,W.LPCWSTR,W.LPCWSTR,W.LPCWSTR,W.LPCWSTR,C.c_int)
SHIFT,CTRL,ALT=0x10,0x11,0x12; WATCH=0x85 # F22, held as a shortcut by nobody
KEYS=[("F24",0,0x87),("Shift+F24",4,0x87),("Ctrl+F24",2,0x87),("Alt+F24",1,0x87),("Ctrl+Shift+F24",6,0x87),("Ctrl+Alt+F24",3,0x87),("Ctrl+Alt+Shift+F24",7,0x87),("Pause",0,0x13)]
ADMIN_KEY=("F23, held by an administrator program",0,0x86); WAYS=["keyboard hook","raw input","key state"]
assert not any(vk in (0x2C,0x5B,0x5C) or mod&8 for _,mod,vk in KEYS+[ADMIN_KEY])
cb=WNDPROC(lambda h,m,w,l: u.DefWindowProcW(h,m,w,l))
def window(title,style,x,y,w,h):
    global _reg
    if "_reg" not in globals(): _reg=WC(proc=cb,name="SpInputTest",bg=6); u.RegisterClassW(C.byref(_reg))
    return u.CreateWindowExW(0,"SpInputTest",title,style,x,y,w,h,None,None,None,None)
def pump(sec,on=None,each=None):
    m=W.MSG(); end=time.time()+sec
    while True:
        while u.PeekMessageW(C.byref(m),None,0,0,1):
            if on: on(m)
            u.DispatchMessageW(C.byref(m))
        if each: each()
        if time.time()>=end: return
        time.sleep(.003)
def put(path,**d):
    with open(path,"a") as f: f.write(json.dumps(d)+"\n")
def rows(path): return [json.loads(x) for x in open(path)] if os.path.exists(path) else []
def wait(path,sec):
    end=time.time()+sec
    while time.time()<end and not os.path.exists(path): time.sleep(.05)
    return os.path.exists(path)
def elevated(): return bool(s32.IsUserAnAdmin())
def input_desktop():
    d=u.OpenInputDesktop(0,False,1); b=C.create_unicode_buffer(256)
    if not d: return None
    u.GetUserObjectInformationW(d,2,b,512,None); u.CloseDesktop(d); return b.value
def listen(dir):
    """The normal program: holds the shortcuts and watches F22 in the three other ways."""
    out=os.path.join(dir,"got.txt"); hw=window("SpNormal",0xCF0000,60,60,420,160); u.ShowWindow(hw,4); got=lambda what: put(out,got=what,t=time.time())
    free=bool(u.RegisterHotKey(hw,99,0x4000,WATCH)); u.UnregisterHotKey(hw,99); put(out,watch_free=free,admin=elevated())
    for i,(n,mod,vk) in enumerate(KEYS): put(out,reg=n,ok=bool(u.RegisterHotKey(hw,i,mod|0x4000,vk)))
    put(out,reg=WAYS[1],ok=bool(u.RegisterRawInputDevices(C.byref(RID(1,6,0x100,hw)),1,C.sizeof(RID)))); down=[False]
    def message(m):
        if m.message==0x312: got(KEYS[m.wParam][0])
        elif m.message==0xFF:
            r=RAW(); n=W.UINT(C.sizeof(RAW)); u.GetRawInputData(m.lParam,0x10000003,C.byref(r),C.byref(n),24)
            if r.type==1 and not r.dev and r.vk==WATCH and not r.flags&1: got(WAYS[1])
    def state():
        now=u.GetAsyncKeyState(WATCH)<0
        if now and not down[0]: got(WAYS[2])
        down[0]=now
    end=time.time()+60
    while time.time()<end and not os.path.exists(os.path.join(dir,"end")): pump(.05,message,state)
def hook(dir):
    """The keyboard hook, in a process of its own: with raw input in the same process it received nothing at all."""
    out=os.path.join(dir,"got-hook.txt")
    def seen(code,wp,lp):
        if code==0:
            e=C.cast(lp,C.POINTER(LL)).contents
            if e.vk==WATCH and e.flags&0x10 and not e.flags&0x80: put(out,got=WAYS[0],t=time.time())
        return u.CallNextHookEx(None,code,wp,lp)
    keep=HOOKPROC(seen); put(out,reg=WAYS[0],ok=bool(u.SetWindowsHookExW(13,keep,k.GetModuleHandleW(None),0)),admin=elevated()); end=time.time()+60
    while time.time()<end and not os.path.exists(os.path.join(dir,"end")): pump(.05)
def press(dir,desk,dry):
    """Runs on the test desktop, with administrator rights if --elevated."""
    out=os.path.join(dir,"sent.txt"); dry=dry=="1"
    try:
        mine=window("SpTester",0xCF0000,520,60,420,160); u.ShowWindow(mine,5); arrived=[]; admin=elevated()
        ok=bool(u.RegisterHotKey(mine,1,0x4000,ADMIN_KEY[2])); put(out,admin_key=ok); pump(1); got=rows(os.path.join(dir,"got.txt"))
        held=[x for x in KEYS if any(g.get("reg")==x[0] and g["ok"] for g in got)]+([ADMIN_KEY] if ok else [])
        if any(g.get("watch_free") for g in got): held.append(("F22",0,WATCH))
        for name,h in [("normal window",u.FindWindowW("SpInputTest","SpNormal")),("administrator window" if admin else "own window",mine),("normal window again",u.FindWindowW("SpInputTest","SpNormal"))]:
            for _ in range(10):
                if dry: break
                if input_desktop()!=desk: raise SystemExit("the test desktop has lost the input")
                a=KI(type=1,vk=0x88); u.SendInput(1,C.byref(a),C.sizeof(KI)); a.flags=2; u.SendInput(1,C.byref(a),C.sizeof(KI)) # an unassigned key: lets us take the focus
                u.SetForegroundWindow(h); pump(.08)
                if u.GetForegroundWindow()==h: break
            pump(.3)
            for n,mod,vk in held:
                for _ in range(3):
                    seq=[v for b,v in ((2,CTRL),(1,ALT),(4,SHIFT)) if mod&b]+[vk]; t=time.time(); sent=False
                    if not dry:
                        if input_desktop()!=desk: raise SystemExit("the test desktop has lost the input")
                        for order,flag in ((seq,0),(seq[::-1],2)):
                            a=(KI*len(seq))(*[KI(type=1,vk=v,scan=u.MapVirtualKeyW(v,0),flags=flag) for v in order]); sent=u.SendInput(len(a),a,C.sizeof(KI))==len(a); pump(.04,lambda m: m.message==0x312 and put(os.path.join(dir,"got-admin.txt"),got=ADMIN_KEY[0],t=time.time()))
                    pump(.07); put(out,case=name,key=n,t=t,sent=sent,focus=u.GetForegroundWindow()==h,admin=admin)
    except BaseException as x: put(out,error=repr(x))
    finally: open(os.path.join(dir,"end"),"w").close()
def start_on(desktop,*args):
    si=SI(cb=C.sizeof(SI),desk=desktop); pi=PI(); cmd=C.create_unicode_buffer(subprocess.list2cmdline([sys.executable,"-I",__file__,*args]))
    if not k.CreateProcessW(None,cmd,None,None,False,0x08000000,None,None,C.byref(si),C.byref(pi)): raise C.WinError(C.get_last_error())
def drive(dir,desk,dry):
    """The part that may be elevated: shows the test desktop, starts the presses there, and returns."""
    back=u.OpenDesktopW("Default",0,False,0x0100); d=u.OpenDesktopW(desk,0,False,0x10000000)
    try:
        if dry=="1" or (d and u.SwitchDesktop(d)): start_on(desk,"press",dir,desk,dry); wait(os.path.join(dir,"end"),40)
        else: put(os.path.join(dir,"sent.txt"),error=f"no test desktop: {C.get_last_error()}")
    finally:
        if dry!="1": u.SwitchDesktop(back)
        for n in ("end","finished"): open(os.path.join(dir,n),"w").close()
def run(dir,opts):
    os.makedirs(dir); desk="SpInputTest%d"%os.getpid(); dh=u.CreateDesktopW(desk,None,None,0,0x10000000,None); assert dh,C.get_last_error(); dry="--dry" in opts
    start_on(desk,"listen",dir); start_on(desk,"hook",dir)
    r=s32.ShellExecuteW(None,"runas" if "--elevated" in opts else "open",sys.executable,subprocess.list2cmdline(["-I",__file__,"drive",dir,desk,"1" if dry else "0"]),None,0)
    if (r or 0)<=32: open(os.path.join(dir,"end"),"w").close(); sys.exit(f"not started (declined?): {r}")
    done=wait(os.path.join(dir,"finished"),55)
    if not dry: u.SwitchDesktop(u.OpenDesktopW("Default",0,False,0x0100))
    got=[x for n in ("got","got-hook","got-admin") for x in rows(os.path.join(dir,n+".txt"))]; sent=rows(os.path.join(dir,"sent.txt")); print("finished:",done)
    for x in got+sent:
        if x.get("ok") is False or "error" in x or x.get("watch_free") is False: print("  problem:",x)
    sent=[x for x in sent if "case" in x]; cases=list(dict.fromkeys(x["case"] for x in sent))
    print("listener elevated:",[g["admin"] for g in got if "admin" in g]," sender elevated:",sorted({x["admin"] for x in sent})); print(f"{'':40}"+"".join(f"{c:>24}" for c in cases))
    for key,label in [(n,n) for n,_,_ in KEYS+[ADMIN_KEY]]+[("F22",w) for w in WAYS]:
        line=""
        for c in cases:
            q=[x for x in sent if x["case"]==c and x["key"]==key]; good=[x for x in q if x["sent"] and x["focus"]]
            line+=f"{sum(any(g.get('got')==label and 0<=g['t']-x['t']<.15 for g in got) for x in good)}/{len(good)}".rjust(24) if q else "not sent".rjust(24)
        print(f"{label+(' (F22)' if key=='F22' else ''):40}"+line)
if __name__=="__main__":
    a=sys.argv[1:]
    if a[0]=="run": run(os.path.abspath(a[1]),a[2:])
    else: {"listen":listen,"hook":hook,"press":press,"drive":drive}[a[0]](*a[1:])
