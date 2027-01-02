"""What Windows says when a program asks it for a picture's thumbnail, as the Explorer does, and who asked.

    python packaging/windows/ask_thumbnail.py PICTURE ANSWER.json

The Explorer runs with the rights of an ordinary program ("medium" integrity), also for an administrator. A program
with more rights than that gets other answers: COM then passes over all classes that are registered for the user alone
(learn.microsoft.com/windows/win32/sysinfo/hkey-classes-root-key, learn.microsoft.com/previous-versions/bb756926), and
the thumbnails of an install for one user are such a class. All programs on GitHub's Windows machines are of that kind,
as User Account Control is off there. So `as_explorer` asks from a process with an ordinary one's rights.

It reads only. test_setup.py uses it; by itself it can be run anywhere.
"""
import ctypes
import json
import os
import platform
import struct
import subprocess
import sys
import tempfile
from ctypes import wintypes as W
from pathlib import Path

OURS = "{409607BC-907D-4FB2-89CB-37ADFFFEF8F7}"
MEDIUM = 0x2000          # SECURITY_MANDATORY_MEDIUM_RID


class Guid(ctypes.Structure):
    _fields_ = [("a", ctypes.c_uint32), ("b", ctypes.c_uint16), ("c", ctypes.c_uint16), ("d", ctypes.c_ubyte * 8)]

    @classmethod
    def of(cls, text):
        import uuid
        return cls.from_buffer_copy(uuid.UUID(text).bytes_le)


class SidAndAttributes(ctypes.Structure):
    _fields_ = [("sid", ctypes.c_void_p), ("attributes", W.DWORD)]


class StartupInfo(ctypes.Structure):
    _fields_ = [("cb", W.DWORD), ("reserved", W.LPWSTR), ("desktop", W.LPWSTR), ("title", W.LPWSTR), ("x", W.DWORD), ("y", W.DWORD),
                ("width", W.DWORD), ("height", W.DWORD), ("columns", W.DWORD), ("rows", W.DWORD), ("fill", W.DWORD), ("flags", W.DWORD),
                ("show", W.WORD), ("reserved2_size", W.WORD), ("reserved2", ctypes.c_void_p), ("input", W.HANDLE), ("output", W.HANDLE), ("error", W.HANDLE)]


class ProcessInformation(ctypes.Structure):
    _fields_ = [("process", W.HANDLE), ("thread", W.HANDLE), ("pid", W.DWORD), ("tid", W.DWORD)]


kernel, adv = (ctypes.WinDLL(n, use_last_error=True) for n in ("kernel32", "advapi32"))
P = ctypes.c_void_p
kernel.GetCurrentProcess.restype = W.HANDLE
for call, args in ((kernel.CloseHandle, (W.HANDLE,)), (kernel.LocalFree, (P,)), (kernel.WaitForSingleObject, (W.HANDLE, W.DWORD)),
                   (kernel.GetExitCodeProcess, (W.HANDLE, P)), (kernel.TerminateProcess, (W.HANDLE, W.UINT)), (kernel.FreeLibrary, (W.HMODULE,)),
                   (kernel.LoadLibraryExW, (W.LPCWSTR, W.HANDLE, W.DWORD)),
                   (adv.OpenProcessToken, (W.HANDLE, W.DWORD, P)), (adv.GetTokenInformation, (W.HANDLE, ctypes.c_int, P, W.DWORD, P)),
                   (adv.SetTokenInformation, (W.HANDLE, ctypes.c_int, P, W.DWORD)), (adv.ConvertSidToStringSidW, (P, P)),
                   (adv.ConvertStringSidToSidW, (W.LPCWSTR, P)), (adv.GetLengthSid, (P,)),
                   (adv.GetSidSubAuthority, (P, W.DWORD)), (adv.GetSidSubAuthorityCount, (P,)),
                   (adv.ConvertStringSecurityDescriptorToSecurityDescriptorW, (W.LPCWSTR, W.DWORD, P, P)),
                   (adv.GetSecurityDescriptorDacl, (P, P, P, P)),
                   (adv.CreateRestrictedToken, (W.HANDLE, W.DWORD, W.DWORD, P, W.DWORD, P, W.DWORD, P, P)),
                   (adv.CreateProcessAsUserW, (W.HANDLE, W.LPCWSTR, W.LPWSTR, P, P, W.BOOL, W.DWORD, P, W.LPCWSTR, P, P))):
    call.argtypes = args
kernel.LoadLibraryExW.restype = W.HMODULE
adv.GetSidSubAuthority.restype = ctypes.POINTER(W.DWORD)
adv.GetSidSubAuthorityCount.restype = ctypes.POINTER(ctypes.c_ubyte)


def worked(done):
    if not done:
        raise ctypes.WinError(ctypes.get_last_error())


def own_token():
    token = W.HANDLE()
    worked(adv.OpenProcessToken(kernel.GetCurrentProcess(), 0x008B, ctypes.byref(token)))      # assign, duplicate, query, adjust its defaults
    return token


def of_token(token, what):
    size = W.DWORD()
    adv.GetTokenInformation(token, what, None, 0, ctypes.byref(size))
    answer = ctypes.create_string_buffer(size.value)
    worked(adv.GetTokenInformation(token, what, answer, size, ctypes.byref(size)))
    return answer


def integrity(token):
    label = of_token(token, 25)          # TokenIntegrityLevel
    sid = SidAndAttributes.from_buffer(label).sid
    return adv.GetSidSubAuthority(sid, adv.GetSidSubAuthorityCount(sid)[0] - 1)[0]


def user(token):
    """The user's SID as text."""
    who, text = of_token(token, 1), W.LPWSTR()          # TokenUser
    worked(adv.ConvertSidToStringSidW(SidAndAttributes.from_buffer(who).sid, ctypes.byref(text)))
    try:
        return text.value
    finally:
        kernel.LocalFree(text)


def ordinary(token):
    """`token` with an ordinary program's rights, as User Account Control gives them to an administrator's programs: not as
    administrator, medium integrity. What it makes belongs to the user, who may open it."""
    less, sid, descriptor, acl = W.HANDLE(), P(), P(), P()
    worked(adv.CreateRestrictedToken(token, 0x4, 0, None, 0, None, 0, None, ctypes.byref(less)))          # LUA_TOKEN
    try:
        me = user(token)
        worked(adv.ConvertStringSidToSidW(me, ctypes.byref(sid)))
        worked(adv.SetTokenInformation(less, 4, ctypes.byref(sid), ctypes.sizeof(sid)))          # TokenOwner
        kernel.LocalFree(sid)
        worked(adv.ConvertStringSecurityDescriptorToSecurityDescriptorW(f"D:(A;;GA;;;{me})(A;;GA;;;SY)", 1, ctypes.byref(descriptor), None))
        there, usual = W.BOOL(), W.BOOL()
        worked(adv.GetSecurityDescriptorDacl(descriptor, ctypes.byref(there), ctypes.byref(acl), ctypes.byref(usual)))
        worked(adv.SetTokenInformation(less, 6, ctypes.byref(acl), ctypes.sizeof(acl)))          # TokenDefaultDacl
        kernel.LocalFree(descriptor)
        worked(adv.ConvertStringSidToSidW(f"S-1-16-{MEDIUM}", ctypes.byref(sid)))
        label = SidAndAttributes(sid, 0x20)          # SE_GROUP_INTEGRITY
        worked(adv.SetTokenInformation(less, 25, ctypes.byref(label), ctypes.sizeof(label) + adv.GetLengthSid(sid)))
        kernel.LocalFree(sid)
    except BaseException:
        kernel.CloseHandle(less)
        raise
    return less


def thumbnail(picture):
    """The error, or 0, of the Explorer's own way to a thumbnail. Its maker runs in a process of Windows'."""
    factory = Guid.of("bcc18b79-ba16-442f-80c4-8a59c30c463b")          # IShellItemImageFactory
    item, bitmap = P(), W.HBITMAP()
    made = ctypes.windll.shell32.SHCreateItemFromParsingName(ctypes.c_wchar_p(str(picture)), None, ctypes.byref(factory), ctypes.byref(item))
    if made != 0:
        raise OSError(f"Windows knows no {picture}: {made & 0xFFFFFFFF:#x}")
    table = ctypes.cast(ctypes.cast(item, ctypes.POINTER(P))[0], ctypes.POINTER(P))
    get = ctypes.WINFUNCTYPE(ctypes.c_long, P, W.SIZE, ctypes.c_int, ctypes.POINTER(W.HBITMAP))(table[3])
    result = get(item, W.SIZE(96, 96), 0x8, ctypes.byref(bitmap))           # SIIGBF_THUMBNAILONLY: never the type's icon
    if bitmap:
        ctypes.windll.gdi32.DeleteObject(bitmap)
    ctypes.WINFUNCTYPE(ctypes.c_ulong, P)(table[2])(item)
    return result & 0xFFFFFFFF


def our_class():
    """The error, or 0, of our class asked of COM by itself, in this process."""
    made, unknown, clsid = P(), Guid.of("00000000-0000-0000-c000-000000000046"), Guid.of(OURS)
    result = ctypes.windll.ole32.CoCreateInstance(ctypes.byref(clsid), None, 1, ctypes.byref(unknown), ctypes.byref(made)) & 0xFFFFFFFF
    if made:
        table = ctypes.cast(ctypes.cast(made, ctypes.POINTER(P))[0], ctypes.POINTER(P))
        ctypes.WINFUNCTYPE(ctypes.c_ulong, P)(table[2])(made)
    return result


def registered():
    """{where: the DLL it names, and whether it loads here}."""
    import winreg
    found = {}
    for name, root in (("the user's", winreg.HKEY_CURRENT_USER), ("everybody's", winreg.HKEY_LOCAL_MACHINE), ("both", winreg.HKEY_CLASSES_ROOT)):
        try:
            dll = winreg.QueryValue(root, ("" if name == "both" else "Software\\Classes\\") + rf"CLSID\{OURS}\InprocServer32")
        except OSError as e:
            found[name] = f"error {e.winerror}"
            continue
        module = kernel.LoadLibraryExW(dll, None, 0x1100)          # from its own folder and Windows'
        found[name] = f"{dll}: {'loads' if module else f'error {ctypes.get_last_error()}'}"
        if module:
            kernel.FreeLibrary(module)
    return found


def answer(picture, full=False):
    """What this process gets. (`full`: with our class, which loads its DLL into this process.)"""
    token = own_token()
    ctypes.windll.ole32.CoInitializeEx(None, 2)
    said = {"integrity": integrity(token), "elevated": struct.unpack("I", of_token(token, 20).raw[:4])[0], "thumbnail": thumbnail(picture)}
    kernel.CloseHandle(token)
    if full:
        said |= {"our class": our_class(), "registered": registered(), "python": platform.machine()}
    return said


def lend(folder):
    """The folder and what is in it, also to the user's ordinary programs: Python makes an administrator's temporary folder
    for administrators alone."""
    token = own_token()
    try:
        subprocess.run(["icacls", str(folder), "/grant", f"*{user(token)}:(OI)(CI)F"], check=True, stdout=subprocess.DEVNULL)
    finally:
        kernel.CloseHandle(token)


def as_explorer(picture, always=False, full=False):
    """What a process with an ordinary program's rights gets: this one, if it is such a one (and not `always`), or one made for it."""
    token = own_token()
    try:
        if integrity(token) <= MEDIUM and not always:
            return answer(picture, full)
        less = ordinary(token)
    finally:
        kernel.CloseHandle(token)
    try:
        with tempfile.TemporaryDirectory(prefix="dfv asks ") as folder:
            lend(folder)
            out = Path(folder) / "answer.json"
            line = subprocess.list2cmdline([sys.executable, "-I", "-B", str(Path(__file__).resolve()), str(picture), str(out), *(["--full"] if full else [])])
            start, made, code = StartupInfo(cb=ctypes.sizeof(StartupInfo)), ProcessInformation(), W.DWORD()
            worked(adv.CreateProcessAsUserW(less, sys.executable, ctypes.create_unicode_buffer(line), None, None, False, 0x08000000, None,
                                            os.environ["SystemRoot"], ctypes.byref(start), ctypes.byref(made)))          # CREATE_NO_WINDOW
            try:
                if kernel.WaitForSingleObject(made.process, 120_000) != 0:
                    kernel.TerminateProcess(made.process, 1)
                    kernel.WaitForSingleObject(made.process, 10_000)
                    raise OSError("the process that asks as the Explorer does didn't end within 2 minutes")
                worked(kernel.GetExitCodeProcess(made.process, ctypes.byref(code)))
            finally:
                kernel.CloseHandle(made.process)
                kernel.CloseHandle(made.thread)
            if not out.is_file():
                raise OSError(f"the process that asks as the Explorer does ended with {code.value:#x} and no answer")
            said = json.loads(out.read_text(encoding="utf-8"))
    finally:
        kernel.CloseHandle(less)
    if "error" in said:
        raise OSError(f"asked as the Explorer does: {said['error']}")
    return said


if __name__ == "__main__":
    try:
        its = answer(sys.argv[1], "--full" in sys.argv)
    except Exception as e:
        its = {"error": repr(e)}
    Path(sys.argv[2]).write_text(json.dumps(its), encoding="utf-8")
