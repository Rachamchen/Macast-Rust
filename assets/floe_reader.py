"""Read-only Windows process memory reader and watcher for FloePlayer (libmpv-2.dll).

Inspects the active FloePlayer (`floe.exe`) process using standard Win32 read-only
process/memory APIs (`OpenProcess` + `ReadProcessMemory`) without DLL injection,
elevation, or modifying FloePlayer.
"""

from __future__ import annotations

import ctypes
from ctypes import wintypes
from dataclasses import asdict, dataclass, field
from datetime import datetime
import mmap
import os
import posixpath
import struct
import threading
import time
from typing import Callable, Dict, Iterable, List, Optional, Tuple
import urllib.parse



# ---------------------------------------------------------------------------
# Win32 / ntdll Constants & Structures
# ---------------------------------------------------------------------------

PROCESS_QUERY_INFORMATION = 0x0400
PROCESS_VM_READ = 0x0010

THREAD_QUERY_INFORMATION = 0x0040
THREAD_QUERY_LIMITED_INFORMATION = 0x0800

TH32CS_SNAPPROCESS = 0x00000002
TH32CS_SNAPTHREAD = 0x00000004
TH32CS_SNAPMODULE = 0x00000008
TH32CS_SNAPMODULE32 = 0x00000010

INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value
ERROR_BAD_LENGTH = 24

MEM_COMMIT = 0x1000
MEM_PRIVATE = 0x20000
PAGE_READWRITE = 0x04

THREAD_BASIC_INFORMATION_CLASS = 0
THREAD_QUERY_SET_WIN32_START_ADDRESS = 9

CF_UNICODETEXT = 13
GMEM_MOVEABLE = 0x0002

MAX_PATH = 260
MAX_MODULE_NAME32 = 255
USER_PTR_MIN = 0x10000
USER_PTR_MAX = 0x7FFFFFFFFFFF

TA_HEADER_SIZE = 0x30
TA_HEADER_PARENT_OFFSET = 0x20

MAX_STACK_SCAN_BYTES = 65536
HEAP_SCAN_CHUNK_BYTES = 1024 * 1024
MAX_HEAP_REGION_BYTES = 64 * 1024 * 1024
MAX_URL_BYTES = 8192


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", wintypes.LONG),
        ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * MAX_PATH),
    ]


class MODULEENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("th32ModuleID", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("GlblcntUsage", wintypes.DWORD),
        ("ProccntUsage", wintypes.DWORD),
        ("modBaseAddr", ctypes.POINTER(ctypes.c_byte)),
        ("modBaseSize", wintypes.DWORD),
        ("hModule", wintypes.HMODULE),
        ("szModule", wintypes.WCHAR * (MAX_MODULE_NAME32 + 1)),
        ("szExePath", wintypes.WCHAR * MAX_PATH),
    ]


class THREADENTRY32(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ThreadID", wintypes.DWORD),
        ("th32OwnerProcessID", wintypes.DWORD),
        ("tpBasePri", wintypes.LONG),
        ("tpDeltaPri", wintypes.LONG),
        ("dwFlags", wintypes.DWORD),
    ]


class MEMORY_BASIC_INFORMATION64(ctypes.Structure):
    _fields_ = [
        ("BaseAddress", ctypes.c_uint64),
        ("AllocationBase", ctypes.c_uint64),
        ("AllocationProtect", wintypes.DWORD),
        ("__alignment1", wintypes.DWORD),
        ("RegionSize", ctypes.c_uint64),
        ("State", wintypes.DWORD),
        ("Protect", wintypes.DWORD),
        ("Type", wintypes.DWORD),
        ("__alignment2", wintypes.DWORD),
    ]


class CLIENT_ID(ctypes.Structure):
    _fields_ = [
        ("UniqueProcess", ctypes.c_void_p),
        ("UniqueThread", ctypes.c_void_p),
    ]


class THREAD_BASIC_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("ExitStatus", ctypes.c_long),
        ("TebBaseAddress", ctypes.c_uint64),
        ("ClientId", CLIENT_ID),
        ("AffinityMask", ctypes.c_uint64),
        ("Priority", ctypes.c_long),
        ("BasePriority", ctypes.c_long),
    ]


if os.name == "nt":
    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _ntdll = ctypes.WinDLL("ntdll", use_last_error=True)
    _user32 = ctypes.WinDLL("user32", use_last_error=True)

    _kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.OpenProcess.restype = wintypes.HANDLE

    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    _kernel32.CloseHandle.restype = wintypes.BOOL

    _kernel32.ReadProcessMemory.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_size_t),
    ]
    _kernel32.ReadProcessMemory.restype = wintypes.BOOL

    _kernel32.VirtualQueryEx.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.POINTER(MEMORY_BASIC_INFORMATION64),
        ctypes.c_size_t,
    ]
    _kernel32.VirtualQueryEx.restype = ctypes.c_size_t

    _kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    _kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE

    _kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    _kernel32.Process32FirstW.restype = wintypes.BOOL
    _kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    _kernel32.Process32NextW.restype = wintypes.BOOL

    _kernel32.Module32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(MODULEENTRY32W)]
    _kernel32.Module32FirstW.restype = wintypes.BOOL
    _kernel32.Module32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(MODULEENTRY32W)]
    _kernel32.Module32NextW.restype = wintypes.BOOL

    _kernel32.Thread32First.argtypes = [wintypes.HANDLE, ctypes.POINTER(THREADENTRY32)]
    _kernel32.Thread32First.restype = wintypes.BOOL
    _kernel32.Thread32Next.argtypes = [wintypes.HANDLE, ctypes.POINTER(THREADENTRY32)]
    _kernel32.Thread32Next.restype = wintypes.BOOL

    _kernel32.OpenThread.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.OpenThread.restype = wintypes.HANDLE

    _kernel32.LocalFree.argtypes = [ctypes.c_void_p]
    _kernel32.LocalFree.restype = ctypes.c_void_p

    if hasattr(_kernel32, "GetThreadDescription"):
        _kernel32.GetThreadDescription.argtypes = [
            wintypes.HANDLE,
            ctypes.POINTER(ctypes.c_void_p),
        ]
        _kernel32.GetThreadDescription.restype = ctypes.c_long

    _ntdll.NtQueryInformationThread.argtypes = [
        wintypes.HANDLE,
        ctypes.c_ulong,
        ctypes.c_void_p,
        ctypes.c_ulong,
        ctypes.POINTER(ctypes.c_ulong),
    ]
    _ntdll.NtQueryInformationThread.restype = ctypes.c_long

    _user32.OpenClipboard.argtypes = [wintypes.HWND]
    _user32.OpenClipboard.restype = wintypes.BOOL
    _user32.CloseClipboard.argtypes = []
    _user32.CloseClipboard.restype = wintypes.BOOL
    _user32.EmptyClipboard.argtypes = []
    _user32.EmptyClipboard.restype = wintypes.BOOL
    _user32.SetClipboardData.argtypes = [wintypes.UINT, wintypes.HANDLE]
    _user32.SetClipboardData.restype = wintypes.HANDLE

    _kernel32.GlobalAlloc.argtypes = [wintypes.UINT, ctypes.c_size_t]
    _kernel32.GlobalAlloc.restype = wintypes.HGLOBAL
    _kernel32.GlobalFree.argtypes = [wintypes.HGLOBAL]
    _kernel32.GlobalFree.restype = wintypes.HGLOBAL
    _kernel32.GlobalLock.argtypes = [wintypes.HGLOBAL]
    _kernel32.GlobalLock.restype = ctypes.c_void_p
    _kernel32.GlobalUnlock.argtypes = [wintypes.HGLOBAL]
    _kernel32.GlobalUnlock.restype = wintypes.BOOL
else:
    _kernel32 = None
    _ntdll = None
    _user32 = None


# ---------------------------------------------------------------------------
# Data Models
# ---------------------------------------------------------------------------

@dataclass
class LibmpvOffsets:
    """Offsets and RVAs extracted dynamically from `libmpv-2.dll`."""

    mpctx_size: int = 0x4E8
    playback_thread_rva: int = 0x10E4DE0
    off_opts: int = 0x18
    off_dispatch: int = 0x48
    off_playback_abort: int = 0x50
    off_path: int = 0x138
    off_stream_open_filename: int = 0x140
    off_stop_play: int = 0x154
    off_demuxer: int = 0x1A0
    off_demuxer_filetype: int = 0x08
    off_demuxer_filesize: int = 0x18
    off_demuxer_filename: int = 0x20
    off_demuxer_duration: int = 0x38
    off_demuxer_metadata: int = 0xD0
    off_opts_force_media_title: int = 0xC8
    resolved_fields: List[str] = field(default_factory=list)
    fallback_fields: List[str] = field(default_factory=list)


@dataclass
class ProcessModuleInfo:
    pid: int
    process_name: str
    dll_base: int
    dll_size: int
    dll_path: str


@dataclass
class FloeStreamInfo:
    pid: int
    tid: int
    mpctx_addr: int
    state: str  # "playing" or "idle"
    url: str
    path: str
    stream_open_filename: str
    stream_path: str
    title: str
    file_format: str
    demuxer: str
    duration_sec: Optional[float]
    file_size_bytes: Optional[int]

    def to_dict(self) -> Dict[str, object]:
        data = asdict(self)
        data["mpctx_addr"] = hex(self.mpctx_addr)
        data["duration_text"] = format_duration(self.duration_sec)
        data["file_size_text"] = format_filesize(self.file_size_bytes)
        return data


@dataclass
class FloeSnapshot:
    process_found: bool
    pids: List[int]
    streams: List[FloeStreamInfo]
    error: str = ""

    @property
    def primary_stream(self) -> Optional[FloeStreamInfo]:
        return self.streams[0] if self.streams else None

    def to_dict(self) -> Dict[str, object]:
        primary = self.primary_stream
        state = (
            primary.state
            if primary
            else ("idle" if self.process_found else "not_running")
        )
        return {
            "process_found": self.process_found,
            "pids": self.pids,
            "state": state,
            "url": primary.url if primary else "",
            "title": primary.title if primary else "",
            "error": self.error,
            "streams": [s.to_dict() for s in self.streams],
        }


@dataclass
class FloeHistoryItem:
    captured_at: str
    url: str
    title: str
    file_format: str
    demuxer: str
    duration_sec: Optional[float]
    file_size_bytes: Optional[int]
    path: str
    stream_open_filename: str
    stream_path: str

    def to_dict(self) -> Dict[str, object]:
        data = asdict(self)
        data["duration_text"] = format_duration(self.duration_sec)
        data["file_size_text"] = format_filesize(self.file_size_bytes)
        return data


# ---------------------------------------------------------------------------
# PE / Dynamic Offset Extraction
# ---------------------------------------------------------------------------

_OFFSET_CACHE: Dict[Tuple[str, int, int], LibmpvOffsets] = {}


def _is_valid_user_ptr(addr: int) -> bool:
    return USER_PTR_MIN <= addr <= USER_PTR_MAX and (addr & 7) == 0


def _in_module(addr: int, dll_base: int, dll_size: int) -> bool:
    return dll_base <= addr < (dll_base + dll_size)


class _PeImageView:
    """Lightweight memory-mapped PE64 reader for `libmpv-2.dll`."""

    def __init__(self, mm: mmap.mmap) -> None:
        self.mm = mm
        if mm[:2] != b"MZ":
            raise ValueError("Not a valid PE file (missing MZ header)")
        pe_off = struct.unpack_from("<I", mm, 0x3C)[0]
        if mm[pe_off : pe_off + 4] != b"PE\x00\x00":
            raise ValueError("Not a valid PE file (missing PE signature)")

        magic = struct.unpack_from("<H", mm, pe_off + 24)[0]
        if magic != 0x20B:
            raise ValueError(f"Unsupported PE format magic: {hex(magic)}")

        self.image_base: int = struct.unpack_from("<Q", mm, pe_off + 24 + 24)[0]
        self.exp_rva: int = struct.unpack_from("<I", mm, pe_off + 24 + 112)[0]
        nsec = struct.unpack_from("<H", mm, pe_off + 6)[0]
        opt_sz = struct.unpack_from("<H", mm, pe_off + 20)[0]
        sec_off = pe_off + 24 + opt_sz

        self.sections: List[Tuple[str, int, int, int, int]] = []
        for i in range(nsec):
            off = sec_off + i * 40
            name = mm[off : off + 8].rstrip(b"\x00").decode("latin1", "replace")
            vsize, va, rsize, rptr = struct.unpack_from("<IIII", mm, off + 8)
            self.sections.append((name, va, vsize, rsize, rptr))

    def rva_to_off(self, rva: int) -> Optional[int]:
        for _, va, vsize, rsize, rptr in self.sections:
            span = max(vsize, rsize)
            if va <= rva < va + span and (rva - va) < rsize:
                return rptr + (rva - va)
        return None

    def va_to_off(self, va_addr: int) -> Optional[int]:
        return self.rva_to_off(va_addr - self.image_base)

    def off_to_va(self, file_off: int) -> Optional[int]:
        for _, va, _, rsize, rptr in self.sections:
            if rptr <= file_off < rptr + rsize:
                return self.image_base + va + (file_off - rptr)
        return None

    def read_cstr(self, va_addr: int, max_len: int = 128) -> Optional[str]:
        off = self.va_to_off(va_addr)
        if off is None:
            return None
        chunk = self.mm[off : off + max_len]
        nul = chunk.find(b"\x00")
        if nul == -1:
            return None
        return chunk[:nul].decode("utf-8", "replace")

    def get_export_rvas(self) -> Dict[str, int]:
        if not self.exp_rva:
            return {}
        eo = self.rva_to_off(self.exp_rva)
        if eo is None:
            return {}
        _, nnames, f_rva, n_rva, o_rva = struct.unpack_from("<IIIII", self.mm, eo + 20)
        fo = self.rva_to_off(f_rva)
        no = self.rva_to_off(n_rva)
        oo = self.rva_to_off(o_rva)
        if fo is None or no is None or oo is None:
            return {}

        exports: Dict[str, int] = {}
        for i in range(nnames):
            str_rva = struct.unpack_from("<I", self.mm, no + i * 4)[0]
            str_off = self.rva_to_off(str_rva)
            if str_off is None:
                continue
            end = self.mm.find(b"\x00", str_off, str_off + 256)
            if end == -1:
                continue
            name = self.mm[str_off:end].decode("ascii", "ignore")
            ord_idx = struct.unpack_from("<H", self.mm, oo + i * 2)[0]
            func_rva = struct.unpack_from("<I", self.mm, fo + ord_idx * 4)[0]
            exports[name] = func_rva
        return exports

    def find_section(self, name: str) -> Optional[Tuple[str, int, int, int, int]]:
        for sec in self.sections:
            if sec[0] == name:
                return sec
        return None


def _decode_rel32_targets(code: bytes, start_va: int, opcode: int) -> List[Tuple[int, int]]:
    results: List[Tuple[int, int]] = []
    idx = 0
    while idx <= len(code) - 5:
        if code[idx] == opcode:
            disp = struct.unpack_from("<i", code, idx + 1)[0]
            target = start_va + idx + 5 + disp
            results.append((start_va + idx, target))
        idx += 1
    return results


def _find_first_mov_qword_mem(code: bytes) -> Optional[int]:
    for idx in range(len(code) - 3):
        b0, b1, b2 = code[idx], code[idx + 1], code[idx + 2]
        if b0 in (0x48, 0x4C) and b1 == 0x8B:
            mod = (b2 >> 6) & 3
            rm = b2 & 7
            if rm != 4:
                if mod == 2 and idx + 7 <= len(code):
                    return struct.unpack_from("<I", code, idx + 3)[0]
                if mod == 1 and idx + 4 <= len(code):
                    return code[idx + 3]
    return None


def _find_all_reg_disp(code: bytes) -> List[Tuple[int, int, int]]:
    found: List[Tuple[int, int, int]] = []
    idx = 0
    while idx < len(code) - 3:
        b0, b1, b2 = code[idx], code[idx + 1], code[idx + 2]
        if b0 in (0x48, 0x4C) and b1 == 0x8B:
            mod = (b2 >> 6) & 3
            rm = b2 & 7
            if rm != 4:
                if mod == 2 and idx + 7 <= len(code):
                    disp = struct.unpack_from("<I", code, idx + 3)[0]
                    found.append((idx, rm, disp))
                    idx += 7
                    continue
                if mod == 1 and idx + 4 <= len(code):
                    found.append((idx, rm, code[idx + 3]))
                    idx += 4
                    continue
        if b0 == 0x83 and (b1 >> 6) == 2 and (b1 & 7) != 4 and idx + 7 <= len(code):
            disp = struct.unpack_from("<I", code, idx + 2)[0]
            found.append((idx, b1 & 7, disp))
            idx += 7
            continue
        if b0 == 0xF2 and b1 == 0x0F and b2 == 0x10 and idx + 4 < len(code):
            b3 = code[idx + 3]
            mod = (b3 >> 6) & 3
            rm = b3 & 7
            if rm != 4:
                if mod == 1 and idx + 5 <= len(code):
                    found.append((idx, rm, code[idx + 4]))
                    idx += 5
                    continue
                if mod == 2 and idx + 8 <= len(code):
                    disp = struct.unpack_from("<I", code, idx + 4)[0]
                    found.append((idx, rm, disp))
                    idx += 8
                    continue
        idx += 1
    return found


def _extract_mp_properties(pe: _PeImageView) -> Dict[str, int]:
    rdata = pe.find_section(".rdata")
    if rdata is None:
        return {}
    _, rdata_rva, _, rdata_rsize, rdata_rptr = rdata
    rdata_bytes = pe.mm[rdata_rptr : rdata_rptr + rdata_rsize]

    needle = b"\x00stream-open-filename\x00"
    pos = pe.mm.find(needle)
    if pos == -1:
        return {}
    str_va = pe.off_to_va(pos + 1)
    if str_va is None:
        return {}

    packed = struct.pack("<Q", str_va)
    ref_idx = rdata_bytes.find(packed)
    if ref_idx == -1:
        return {}

    anchor_va = pe.image_base + rdata_rva + ref_idx
    start_va = anchor_va
    for _ in range(300):
        prev_off = pe.va_to_off(start_va - 0x20)
        if prev_off is None:
            break
        np, fp, _, _ = struct.unpack_from("<QQQQ", pe.mm, prev_off)
        if np == 0 or fp == 0:
            break
        s = pe.read_cstr(np, 64)
        if not s or not all(32 <= ord(c) < 127 for c in s):
            break
        start_va -= 0x20

    props: Dict[str, int] = {}
    cur_va = start_va
    for _ in range(500):
        off = pe.va_to_off(cur_va)
        if off is None:
            break
        np, fp, _, _ = struct.unpack_from("<QQQQ", pe.mm, off)
        if np == 0 or fp == 0:
            break
        s = pe.read_cstr(np, 64)
        if not s or not all(32 <= ord(c) < 127 for c in s):
            break
        props[s] = fp
        cur_va += 0x20
    return props


def parse_libmpv_offsets(dll_path: str) -> LibmpvOffsets:
    """Dynamically extract MPContext / Demuxer / property offsets from `libmpv-2.dll`."""
    try:
        st = os.stat(dll_path)
        cache_key = (os.path.normcase(os.path.abspath(dll_path)), st.st_mtime_ns, st.st_size)
        if cache_key in _OFFSET_CACHE:
            return _OFFSET_CACHE[cache_key]
    except OSError:
        cache_key = None

    offsets = LibmpvOffsets()
    resolved: List[str] = []
    fallbacks: List[str] = []

    def mark(name: str, val: Optional[int], attr: str) -> None:
        if val is not None:
            setattr(offsets, attr, val)
            resolved.append(name)
        else:
            fallbacks.append(name)

    with open(dll_path, "rb") as f:
        with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
            pe = _PeImageView(mm)
            exports = pe.get_export_rvas()

            mp_create_va: Optional[int] = None
            playback_thread_rva: Optional[int] = None
            mpv_create_rva = exports.get("mpv_create")
            if mpv_create_rva:
                mc_off = pe.rva_to_off(mpv_create_rva)
                if mc_off is not None:
                    mc_va = pe.image_base + mpv_create_rva
                    mc_bytes = mm[mc_off : mc_off + 0xB0]
                    for idx in range(len(mc_bytes) - 5):
                        if mc_bytes[idx] == 0xE8:
                            disp = struct.unpack_from("<i", mc_bytes, idx + 1)[0]
                            mp_create_va = mc_va + idx + 5 + disp
                            break
                    lea_idx = mc_bytes.find(b"\x4c\x8d\x05")
                    if lea_idx != -1 and lea_idx + 7 <= len(mc_bytes):
                        disp = struct.unpack_from("<i", mc_bytes, lea_idx + 3)[0]
                        target_va = mc_va + lea_idx + 7 + disp
                        playback_thread_rva = target_va - pe.image_base
            mark("playback_thread_rva", playback_thread_rva, "playback_thread_rva")

            mpctx_size: Optional[int] = None
            off_dispatch: Optional[int] = None
            off_playback_abort: Optional[int] = None
            if mp_create_va is not None:
                m_off = pe.va_to_off(mp_create_va)
                if m_off is not None:
                    m_bytes = mm[m_off : m_off + 0x3A0]
                    sz_idx = m_bytes.find(b"\x48\xc7\x00")
                    if sz_idx != -1 and sz_idx + 7 <= len(m_bytes):
                        cand_sz = struct.unpack_from("<I", m_bytes, sz_idx + 3)[0]
                        if 0x200 <= cand_sz <= 0x2000:
                            mpctx_size = cand_sz
                    disp_idx = m_bytes.find(b"\x48\x89\x5e")
                    if disp_idx != -1 and disp_idx + 4 <= len(m_bytes):
                        raw_off = m_bytes[disp_idx + 3]
                        if raw_off > TA_HEADER_SIZE:
                            off_dispatch = raw_off - TA_HEADER_SIZE
                    abort_idx = m_bytes.find(b"\x4c\x89\xb6")
                    if abort_idx != -1 and abort_idx + 7 <= len(m_bytes):
                        raw_off = struct.unpack_from("<I", m_bytes, abort_idx + 3)[0]
                        if raw_off > TA_HEADER_SIZE:
                            off_playback_abort = raw_off - TA_HEADER_SIZE

            mark("mpctx_size", mpctx_size, "mpctx_size")
            mark("off_dispatch", off_dispatch, "off_dispatch")
            mark("off_playback_abort", off_playback_abort, "off_playback_abort")

            props = _extract_mp_properties(pe)

            def prop_code(prop_name: str, length: int = 0x60) -> Tuple[Optional[int], bytes]:
                va = props.get(prop_name)
                if va is None:
                    return None, b""
                off = pe.va_to_off(va)
                if off is None:
                    return None, b""
                return va, mm[off : off + length]

            _, code = prop_code("path", 0x24)
            mark("off_path", _find_first_mov_qword_mem(code) if code else None, "off_path")

            _, code = prop_code("stream-open-filename", 0x30)
            mark(
                "off_stream_open_filename",
                _find_first_mov_qword_mem(code) if code else None,
                "off_stream_open_filename",
            )

            _, code = prop_code("stream-path", 0x30)
            disps = _find_all_reg_disp(code) if code else []
            mark("off_demuxer", disps[0][2] if len(disps) >= 1 else None, "off_demuxer")
            mark(
                "off_demuxer_filename",
                disps[1][2] if len(disps) >= 2 else None,
                "off_demuxer_filename",
            )

            _, code = prop_code("file-format", 0x30)
            disps = _find_all_reg_disp(code) if code else []
            mark(
                "off_demuxer_filetype",
                disps[1][2] if len(disps) >= 2 else None,
                "off_demuxer_filetype",
            )

            _, code = prop_code("file-size", 0x30)
            disps = _find_all_reg_disp(code) if code else []
            mark(
                "off_demuxer_filesize",
                disps[1][2] if len(disps) >= 2 else None,
                "off_demuxer_filesize",
            )

            _, code = prop_code("duration", 0x40)
            disps = _find_all_reg_disp(code) if code else []
            mark(
                "off_demuxer_duration",
                disps[1][2] if len(disps) >= 2 else None,
                "off_demuxer_duration",
            )

            _, code = prop_code("idle-active", 0x30)
            cmp_idx = code.find(b"\x83\xb9") if code else -1
            stop_play_off = (
                struct.unpack_from("<I", code, cmp_idx + 2)[0]
                if cmp_idx != -1 and cmp_idx + 7 <= len(code)
                else None
            )
            mark("off_stop_play", stop_play_off, "off_stop_play")

            mt_va, code = prop_code("media-title", 0x30)
            off_opts: Optional[int] = None
            off_force_title: Optional[int] = None
            off_demuxer_metadata: Optional[int] = None
            if mt_va is not None and code:
                calls = _decode_rel32_targets(code, mt_va, 0xE8)
                if calls:
                    gmt_va = calls[0][1]
                    gmt_off = pe.va_to_off(gmt_va)
                    if gmt_off is not None:
                        gmt_bytes = mm[gmt_off : gmt_off + 0x55]
                        gmt_disps = _find_all_reg_disp(gmt_bytes)
                        if len(gmt_disps) >= 4:
                            off_opts = gmt_disps[0][2]
                            off_force_title = gmt_disps[1][2]
                            off_demuxer_metadata = gmt_disps[3][2]

            mark("off_opts", off_opts, "off_opts")
            mark("off_opts_force_media_title", off_force_title, "off_opts_force_media_title")
            mark("off_demuxer_metadata", off_demuxer_metadata, "off_demuxer_metadata")

    offsets.resolved_fields = resolved
    offsets.fallback_fields = fallbacks
    if cache_key is not None:
        _OFFSET_CACHE[cache_key] = offsets
    return offsets


# ---------------------------------------------------------------------------
# Process / Module / Thread / Memory Inspection Helpers
# ---------------------------------------------------------------------------

def _read_memory(h_proc: int, addr: int, size: int) -> Optional[bytes]:
    if addr <= 0 or size <= 0:
        return None
    buf = ctypes.create_string_buffer(size)
    bytes_read = ctypes.c_size_t(0)
    ok = _kernel32.ReadProcessMemory(
        h_proc,
        ctypes.c_void_p(addr),
        buf,
        size,
        ctypes.byref(bytes_read),
    )
    if not ok or bytes_read.value == 0:
        return None
    return buf.raw[: bytes_read.value]


def _read_u64(h_proc: int, addr: int) -> Optional[int]:
    raw = _read_memory(h_proc, addr, 8)
    if raw is None or len(raw) < 8:
        return None
    return struct.unpack_from("<Q", raw, 0)[0]


def _read_i64(h_proc: int, addr: int) -> Optional[int]:
    raw = _read_memory(h_proc, addr, 8)
    if raw is None or len(raw) < 8:
        return None
    return struct.unpack_from("<q", raw, 0)[0]


def _read_f64(h_proc: int, addr: int) -> Optional[float]:
    raw = _read_memory(h_proc, addr, 8)
    if raw is None or len(raw) < 8:
        return None
    return struct.unpack_from("<d", raw, 0)[0]


def _read_i32(h_proc: int, addr: int) -> Optional[int]:
    raw = _read_memory(h_proc, addr, 4)
    if raw is None or len(raw) < 4:
        return None
    return struct.unpack_from("<i", raw, 0)[0]


def _read_u32(h_proc: int, addr: int) -> Optional[int]:
    raw = _read_memory(h_proc, addr, 4)
    if raw is None or len(raw) < 4:
        return None
    return struct.unpack_from("<I", raw, 0)[0]


def _read_cstr(h_proc: int, addr: int, max_bytes: int = MAX_URL_BYTES) -> str:
    if not (USER_PTR_MIN <= addr <= USER_PTR_MAX):
        return ""
    chunks: List[bytes] = []
    offset = 0
    step = 512
    while offset < max_bytes:
        to_read = min(step, max_bytes - offset)
        raw = _read_memory(h_proc, addr + offset, to_read)
        if not raw:
            break
        nul = raw.find(b"\x00")
        if nul != -1:
            chunks.append(raw[:nul])
            break
        chunks.append(raw)
        if len(raw) < to_read:
            break
        offset += to_read

    data = b"".join(chunks)
    if not data:
        return ""
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return data.decode("mbcs", errors="replace")


def _list_process_pids(process_name: str = "floe.exe") -> List[int]:
    if os.name != "nt":
        return []

    all_pids: List[int] = []
    target_lower = process_name.lower()

    snap = _kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snap != INVALID_HANDLE_VALUE:
        try:
            entry = PROCESSENTRY32W()
            entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
            ok = _kernel32.Process32FirstW(snap, ctypes.byref(entry))
            while ok:
                if entry.szExeFile.lower() == target_lower:
                    all_pids.append(int(entry.th32ProcessID))
                ok = _kernel32.Process32NextW(snap, ctypes.byref(entry))
        finally:
            _kernel32.CloseHandle(snap)
    return all_pids


def _find_module_in_pid(
    pid: int,
    process_name: str = "floe.exe",
    module_name: str = "libmpv-2.dll",
) -> Optional[ProcessModuleInfo]:
    mod_lower = module_name.lower()
    mod_snap = INVALID_HANDLE_VALUE
    for _ in range(3):
        mod_snap = _kernel32.CreateToolhelp32Snapshot(
            TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid
        )
        if mod_snap != INVALID_HANDLE_VALUE:
            break
        if ctypes.get_last_error() != ERROR_BAD_LENGTH:
            break

    if mod_snap == INVALID_HANDLE_VALUE:
        return None
    try:
        mentry = MODULEENTRY32W()
        mentry.dwSize = ctypes.sizeof(MODULEENTRY32W)
        ok = _kernel32.Module32FirstW(mod_snap, ctypes.byref(mentry))
        while ok:
            if mentry.szModule.lower() == mod_lower:
                base_addr = ctypes.cast(mentry.modBaseAddr, ctypes.c_void_p).value or 0
                return ProcessModuleInfo(
                    pid=pid,
                    process_name=process_name,
                    dll_base=base_addr,
                    dll_size=int(mentry.modBaseSize),
                    dll_path=str(mentry.szExePath),
                )
            ok = _kernel32.Module32NextW(mod_snap, ctypes.byref(mentry))
    finally:
        _kernel32.CloseHandle(mod_snap)
    return None


def find_target_processes(
    process_name: str = "floe.exe",
    module_name: str = "libmpv-2.dll",
) -> Tuple[List[int], List[ProcessModuleInfo]]:
    if os.name != "nt":
        return [], []

    all_pids = _list_process_pids(process_name)
    matched_modules: List[ProcessModuleInfo] = []
    for pid in all_pids:
        mod = _find_module_in_pid(pid, process_name, module_name)
        if mod is not None:
            matched_modules.append(mod)

    return all_pids, matched_modules


def _list_process_threads(pid: int) -> List[int]:
    tids: List[int] = []
    snap = _kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)
    if snap == INVALID_HANDLE_VALUE:
        return tids
    try:
        entry = THREADENTRY32()
        entry.dwSize = ctypes.sizeof(THREADENTRY32)
        ok = _kernel32.Thread32First(snap, ctypes.byref(entry))
        while ok:
            if entry.th32OwnerProcessID == pid:
                tids.append(int(entry.th32ThreadID))
            ok = _kernel32.Thread32Next(snap, ctypes.byref(entry))
    finally:
        _kernel32.CloseHandle(snap)
    return tids


def _get_thread_description(h_thread: int) -> str:
    if not hasattr(_kernel32, "GetThreadDescription"):
        return ""
    desc_ptr = ctypes.c_void_p()
    hr = _kernel32.GetThreadDescription(h_thread, ctypes.byref(desc_ptr))
    if hr < 0 or not desc_ptr.value:
        return ""
    try:
        return ctypes.wstring_at(desc_ptr.value)
    finally:
        _kernel32.LocalFree(desc_ptr)


def _get_thread_start_addr(h_thread: int) -> int:
    start_addr = ctypes.c_uint64(0)
    ret_len = ctypes.c_ulong(0)
    status = _ntdll.NtQueryInformationThread(
        h_thread,
        THREAD_QUERY_SET_WIN32_START_ADDRESS,
        ctypes.byref(start_addr),
        ctypes.sizeof(start_addr),
        ctypes.byref(ret_len),
    )
    if status != 0:
        return 0
    return int(start_addr.value)


def _get_thread_teb(h_thread: int) -> int:
    tbi = THREAD_BASIC_INFORMATION()
    ret_len = ctypes.c_ulong(0)
    status = _ntdll.NtQueryInformationThread(
        h_thread,
        THREAD_BASIC_INFORMATION_CLASS,
        ctypes.byref(tbi),
        ctypes.sizeof(tbi),
        ctypes.byref(ret_len),
    )
    if status != 0:
        return 0
    return int(tbi.TebBaseAddress)


def _is_valid_mpctx(
    h_proc: int,
    cand: int,
    dll_base: int,
    dll_size: int,
    offsets: LibmpvOffsets,
) -> bool:
    if not _is_valid_user_ptr(cand):
        return False

    hdr = _read_memory(h_proc, cand - TA_HEADER_SIZE, TA_HEADER_SIZE)
    if hdr is None or len(hdr) < TA_HEADER_SIZE:
        return False
    size_val = struct.unpack_from("<Q", hdr, 0)[0]
    parent_val = struct.unpack_from("<Q", hdr, TA_HEADER_PARENT_OFFSET)[0]
    if size_val != offsets.mpctx_size or parent_val != 0:
        return False

    stop_play = _read_u32(h_proc, cand + offsets.off_stop_play)
    if stop_play is None or stop_play > 5:
        return False

    dispatch_ptr = _read_u64(h_proc, cand + offsets.off_dispatch)
    if dispatch_ptr is None or not _is_valid_user_ptr(dispatch_ptr):
        return False
    dispatch_dtor = _read_u64(h_proc, dispatch_ptr - 8)
    if dispatch_dtor is None or not _in_module(dispatch_dtor, dll_base, dll_size):
        return False

    abort_ptr = _read_u64(h_proc, cand + offsets.off_playback_abort)
    if abort_ptr is None or not _is_valid_user_ptr(abort_ptr):
        return False
    abort_dtor = _read_u64(h_proc, abort_ptr - 8)
    if abort_dtor is None or not _in_module(abort_dtor, dll_base, dll_size):
        return False

    demuxer_ptr = _read_u64(h_proc, cand + offsets.off_demuxer)
    if demuxer_ptr is None:
        return False
    if demuxer_ptr != 0:
        if not _is_valid_user_ptr(demuxer_ptr):
            return False
        desc_ptr = _read_u64(h_proc, demuxer_ptr)
        if desc_ptr is None or not _in_module(desc_ptr, dll_base, dll_size):
            return False

    return True


def _find_mpctx_via_threads(
    h_proc: int,
    pid: int,
    dll_base: int,
    dll_size: int,
    offsets: LibmpvOffsets,
) -> Dict[int, int]:
    found: Dict[int, int] = {}
    expected_start = dll_base + offsets.playback_thread_rva

    for tid in _list_process_threads(pid):
        h_thread = _kernel32.OpenThread(THREAD_QUERY_INFORMATION, False, tid)
        if not h_thread:
            h_thread = _kernel32.OpenThread(THREAD_QUERY_LIMITED_INFORMATION, False, tid)
        if not h_thread:
            continue
        try:
            start_addr = _get_thread_start_addr(h_thread)
            desc = _get_thread_description(h_thread)
            # libmpv built with MinGW winpthreads launches "core" via ucrtbase,
            # so desc=="core" may have start_addr outside libmpv-2.dll; _is_valid_mpctx
            # strictly verifies pointers against dll_base/dll_size below.
            is_playback_thread = (start_addr == expected_start) or (desc == "core")
            if not is_playback_thread:
                continue

            teb = _get_thread_teb(h_thread)
            if not teb:
                continue
            stack_base = _read_u64(h_proc, teb + 0x08)
            stack_limit = _read_u64(h_proc, teb + 0x10)
            if not stack_base or not stack_limit or stack_base <= stack_limit:
                continue

            scan_size = min(stack_base - stack_limit, MAX_STACK_SCAN_BYTES)
            scan_start = stack_base - scan_size
            stack_bytes = _read_memory(h_proc, scan_start, scan_size)
            if not stack_bytes:
                continue

            seen_cands = set()
            for off in range(0, len(stack_bytes) - 7, 8):
                cand = struct.unpack_from("<Q", stack_bytes, off)[0]
                if cand in seen_cands or not _is_valid_user_ptr(cand):
                    continue
                seen_cands.add(cand)
                if _is_valid_mpctx(h_proc, cand, dll_base, dll_size, offsets):
                    found[cand] = tid
                    break
        finally:
            _kernel32.CloseHandle(h_thread)

    return found


def _find_mpctx_via_heap(
    h_proc: int,
    dll_base: int,
    dll_size: int,
    offsets: LibmpvOffsets,
) -> Dict[int, int]:
    found: Dict[int, int] = {}
    needle = struct.pack("<Q", offsets.mpctx_size)
    addr = USER_PTR_MIN
    mbi = MEMORY_BASIC_INFORMATION64()
    mbi_size = ctypes.sizeof(mbi)
    chunk_limit = min(HEAP_SCAN_CHUNK_BYTES, 1024 * 1024)
    buf = ctypes.create_string_buffer(chunk_limit)
    bytes_read = ctypes.c_size_t(0)

    while addr < USER_PTR_MAX:
        ret = _kernel32.VirtualQueryEx(
            h_proc, ctypes.c_void_p(addr), ctypes.byref(mbi), mbi_size
        )
        if ret == 0:
            break
        region_base = int(mbi.BaseAddress)
        region_size = int(mbi.RegionSize)
        if region_size == 0:
            break

        if (
            mbi.State == MEM_COMMIT
            and mbi.Type == MEM_PRIVATE
            and mbi.Protect == PAGE_READWRITE
            and region_size <= MAX_HEAP_REGION_BYTES
        ):
            offset = 0
            while offset < region_size:
                read_sz = min(chunk_limit, region_size - offset)
                ok = _kernel32.ReadProcessMemory(
                    h_proc,
                    ctypes.c_void_p(region_base + offset),
                    buf,
                    read_sz,
                    ctypes.byref(bytes_read),
                )
                n_read = int(bytes_read.value)
                if not ok or n_read <= 0:
                    break
                chunk = buf.raw[:n_read]
                search_pos = 0
                while True:
                    idx = chunk.find(needle, search_pos)
                    if idx == -1:
                        break
                    if (idx & 7) == 0:
                        cand = region_base + offset + idx + TA_HEADER_SIZE
                        if cand not in found and _is_valid_mpctx(
                            h_proc, cand, dll_base, dll_size, offsets
                        ):
                            found[cand] = 0
                    search_pos = idx + 8
                offset += n_read

        next_addr = region_base + region_size
        if next_addr <= addr:
            break
        addr = next_addr

    return found


# ---------------------------------------------------------------------------
# Stream Extraction, Ranking & Formatting
# ---------------------------------------------------------------------------

def choose_best_url(path: str, stream_open_filename: str, stream_path: str) -> str:
    """Pick the most direct playable URL/path from libmpv's three path fields."""
    candidates = [
        (stream_open_filename or "").strip(),
        (stream_path or "").strip(),
        (path or "").strip(),
    ]
    for c in candidates:
        if "://" in c:
            return c
    for c in candidates:
        if c:
            return c
    return ""


def _read_metadata_title(
    h_proc: int,
    demuxer_ptr: int,
    offsets: LibmpvOffsets,
) -> str:
    meta_ptr = _read_u64(h_proc, demuxer_ptr + offsets.off_demuxer_metadata)
    if not meta_ptr or not _is_valid_user_ptr(meta_ptr):
        return ""
    keys_ptr = _read_u64(h_proc, meta_ptr + 0x00)
    vals_ptr = _read_u64(h_proc, meta_ptr + 0x08)
    num_keys = _read_i32(h_proc, meta_ptr + 0x10)
    if (
        not keys_ptr
        or not vals_ptr
        or not _is_valid_user_ptr(keys_ptr)
        or not _is_valid_user_ptr(vals_ptr)
        or num_keys is None
        or num_keys <= 0
    ):
        return ""

    count = min(num_keys, 64)
    keys_raw = _read_memory(h_proc, keys_ptr, count * 8)
    vals_raw = _read_memory(h_proc, vals_ptr, count * 8)
    if not keys_raw or not vals_raw:
        return ""

    icy_title = ""
    tag_title = ""
    limit = min(len(keys_raw), len(vals_raw)) // 8
    for i in range(limit):
        k_addr = struct.unpack_from("<Q", keys_raw, i * 8)[0]
        v_addr = struct.unpack_from("<Q", vals_raw, i * 8)[0]
        k = _read_cstr(h_proc, k_addr, 128).lower()
        if k == "icy-title" and not icy_title:
            icy_title = _read_cstr(h_proc, v_addr, 512)
        elif k == "title" and not tag_title:
            tag_title = _read_cstr(h_proc, v_addr, 512)
        if icy_title:
            break
    return icy_title or tag_title


def _fallback_title_from_url(url: str) -> str:
    if not url:
        return ""
    if "://" in url:
        parsed = urllib.parse.urlparse(url)
        tail = urllib.parse.unquote(posixpath.basename(parsed.path))
        if tail and tail not in ("stream", "master.m3u8", "index.m3u8"):
            return tail
    return os.path.basename(url) or url


def _read_mpctx_stream(
    h_proc: int,
    pid: int,
    tid: int,
    mpctx_addr: int,
    offsets: LibmpvOffsets,
) -> FloeStreamInfo:
    path_ptr = _read_u64(h_proc, mpctx_addr + offsets.off_path) or 0
    sof_ptr = _read_u64(h_proc, mpctx_addr + offsets.off_stream_open_filename) or 0
    stop_play = _read_u32(h_proc, mpctx_addr + offsets.off_stop_play)
    demuxer_ptr = _read_u64(h_proc, mpctx_addr + offsets.off_demuxer) or 0

    path = _read_cstr(h_proc, path_ptr)
    stream_open_filename = _read_cstr(h_proc, sof_ptr)

    stream_path = ""
    file_format = ""
    demuxer_name = ""
    duration_sec: Optional[float] = None
    file_size_bytes: Optional[int] = None
    meta_title = ""

    if demuxer_ptr and _is_valid_user_ptr(demuxer_ptr):
        sp_ptr = _read_u64(h_proc, demuxer_ptr + offsets.off_demuxer_filename) or 0
        stream_path = _read_cstr(h_proc, sp_ptr)

        desc_ptr = _read_u64(h_proc, demuxer_ptr) or 0
        if desc_ptr and _is_valid_user_ptr(desc_ptr):
            demuxer_name_ptr = _read_u64(h_proc, desc_ptr) or 0
            demuxer_name = _read_cstr(h_proc, demuxer_name_ptr, 128)

        ft_ptr = _read_u64(h_proc, demuxer_ptr + offsets.off_demuxer_filetype) or 0
        file_format = _read_cstr(h_proc, ft_ptr, 128) or demuxer_name

        dur = _read_f64(h_proc, demuxer_ptr + offsets.off_demuxer_duration)
        if dur is not None and dur >= 0:
            duration_sec = round(dur, 3)

        fsz = _read_i64(h_proc, demuxer_ptr + offsets.off_demuxer_filesize)
        if fsz is not None and fsz >= 0:
            file_size_bytes = fsz

        meta_title = _read_metadata_title(h_proc, demuxer_ptr, offsets)

    force_title = ""
    opts_ptr = _read_u64(h_proc, mpctx_addr + offsets.off_opts) or 0
    if opts_ptr and _is_valid_user_ptr(opts_ptr):
        ft_ptr = _read_u64(h_proc, opts_ptr + offsets.off_opts_force_media_title) or 0
        force_title = _read_cstr(h_proc, ft_ptr, 512)

    best_url = choose_best_url(path, stream_open_filename, stream_path)
    state = "idle" if (not best_url or stop_play == 4) else "playing"
    title = force_title or meta_title or _fallback_title_from_url(best_url)

    return FloeStreamInfo(
        pid=pid,
        tid=tid,
        mpctx_addr=mpctx_addr,
        state=state,
        url=best_url,
        path=path,
        stream_open_filename=stream_open_filename,
        stream_path=stream_path,
        title=title,
        file_format=file_format,
        demuxer=demuxer_name,
        duration_sec=duration_sec,
        file_size_bytes=file_size_bytes,
    )


def sort_streams(streams: Iterable[FloeStreamInfo]) -> List[FloeStreamInfo]:
    """Rank active main playback streams before seek-preview or idle instances."""

    def sort_key(s: FloeStreamInfo) -> Tuple[int, int, int, int, float, int]:
        is_playing = 1 if (s.state == "playing" and s.url) else 0
        has_url = 1 if s.url else 0
        has_demuxer = 1 if (s.demuxer or s.file_format) else 0
        has_duration = 1 if (s.duration_sec is not None and s.duration_sec > 0) else 0
        dur = s.duration_sec or 0.0
        has_size = 1 if (s.file_size_bytes is not None and s.file_size_bytes > 0) else 0
        return (is_playing, has_url, has_demuxer, has_duration, dur, has_size)

    return sorted(streams, key=sort_key, reverse=True)


def format_duration(seconds: Optional[float]) -> str:
    if seconds is None or seconds < 0:
        return "-"
    total = int(round(seconds))
    h, rem = divmod(total, 3600)
    m, s = divmod(rem, 60)
    if h > 0:
        return f"{h:02d}:{m:02d}:{s:02d}"
    return f"{m:02d}:{s:02d}"


def format_filesize(size_bytes: Optional[int]) -> str:
    if size_bytes is None or size_bytes < 0:
        return "-"
    units = ["B", "KB", "MB", "GB", "TB"]
    val = float(size_bytes)
    for unit in units:
        if val < 1024.0 or unit == units[-1]:
            if unit == "B":
                return f"{int(val)} B"
            return f"{val:.2f} {unit}"
        val /= 1024.0
    return f"{size_bytes} B"


def copy_to_clipboard(text: str) -> bool:
    """Copy Unicode text to the Windows clipboard via user32/kernel32."""
    if not text:
        return False
    if os.name == "nt" and _user32 is not None and _kernel32 is not None:
        data = (text + "\x00").encode("utf-16-le")
        if _user32.OpenClipboard(None):
            h_mem = None
            try:
                _user32.EmptyClipboard()
                h_mem = _kernel32.GlobalAlloc(GMEM_MOVEABLE, len(data))
                if h_mem:
                    ptr = _kernel32.GlobalLock(h_mem)
                    if ptr:
                        try:
                            ctypes.memmove(ptr, data, len(data))
                        finally:
                            _kernel32.GlobalUnlock(h_mem)
                        if _user32.SetClipboardData(CF_UNICODETEXT, h_mem):
                            h_mem = None
                            return True
            finally:
                if h_mem is not None:
                    _kernel32.GlobalFree(h_mem)
                _user32.CloseClipboard()
    try:
        import pyperclip
        pyperclip.copy(text)
        return True
    except Exception:
        return False


# ---------------------------------------------------------------------------
# Stateful Reader Session & Background Watcher
# ---------------------------------------------------------------------------

class FloeReaderSession:
    """Polls FloePlayer processes and caches discovered `MPContext*` addresses."""

    def __init__(
        self,
        process_name: str = "floe.exe",
        module_name: str = "libmpv-2.dll",
    ) -> None:
        self.process_name = process_name
        self.module_name = module_name
        # pid -> (dll_base, dll_size, dll_path, offsets, known_addrs, last_thread_scan, last_heap_scan, heap_backoff)
        self._cache: Dict[
            int,
            Tuple[int, int, str, LibmpvOffsets, Dict[int, int], float, float, float],
        ] = {}
        # pid -> (ProcessModuleInfo | None, checked_at_monotonic)
        self._module_cache: Dict[int, Tuple[Optional[ProcessModuleInfo], float]] = {}

    def poll(self, force_rescan: bool = False) -> FloeSnapshot:
        if os.name != "nt":
            return FloeSnapshot(
                process_found=False,
                pids=[],
                streams=[],
                error="仅支持 Windows 系统",
            )

        now = time.monotonic()
        all_pids = _list_process_pids(self.process_name)
        if not all_pids:
            self._cache.clear()
            self._module_cache.clear()
            return FloeSnapshot(process_found=False, pids=[], streams=[])

        pid_set = set(all_pids)
        for stale_pid in list(self._cache.keys()):
            if stale_pid not in pid_set:
                del self._cache[stale_pid]
        for stale_pid in list(self._module_cache.keys()):
            if stale_pid not in pid_set:
                del self._module_cache[stale_pid]

        modules: List[ProcessModuleInfo] = []
        for pid in all_pids:
            mod_entry = self._module_cache.get(pid)
            need_mod_check = (
                force_rescan
                or mod_entry is None
                or (mod_entry[0] is None and (now - mod_entry[1]) >= 5.0)
            )
            if need_mod_check:
                mod = _find_module_in_pid(pid, self.process_name, self.module_name)
                self._module_cache[pid] = (mod, now)
            else:
                mod = mod_entry[0]
            if mod is not None:
                modules.append(mod)

        if not modules:
            return FloeSnapshot(
                process_found=True,
                pids=all_pids,
                streams=[],
                error="FloePlayer 后台服务已运行，但尚未加载播放器核心 (libmpv-2.dll)",
            )

        streams: List[FloeStreamInfo] = []
        errors: List[str] = []

        cached_mods: List[ProcessModuleInfo] = []
        discovery_mods: List[ProcessModuleInfo] = []
        for mod in modules:
            cached = self._cache.get(mod.pid)
            if (
                cached is not None
                and cached[0] == mod.dll_base
                and cached[1] == mod.dll_size
                and cached[4]
            ):
                cached_mods.append(mod)
            else:
                discovery_mods.append(mod)

        # Pass 1: Fast path for PIDs with previously validated MPContext addresses
        for mod in cached_mods:
            cached = self._cache[mod.pid]
            offsets = cached[3]
            h_proc = _kernel32.OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, mod.pid
            )
            if not h_proc:
                err = ctypes.get_last_error()
                errors.append(f"无法打开进程 PID={mod.pid} (错误码 {err})")
                continue

            try:
                valid_addrs: Dict[int, int] = {}
                for addr, tid in cached[4].items():
                    if _is_valid_mpctx(
                        h_proc, addr, mod.dll_base, mod.dll_size, offsets
                    ):
                        valid_addrs[addr] = tid

                if valid_addrs and not force_rescan:
                    self._cache[mod.pid] = (
                        mod.dll_base,
                        mod.dll_size,
                        mod.dll_path,
                        offsets,
                        valid_addrs,
                        cached[5],
                        cached[6],
                        6.0,
                    )
                    for addr, tid in valid_addrs.items():
                        streams.append(_read_mpctx_stream(h_proc, mod.pid, tid, addr, offsets))
                else:
                    discovery_mods.append(mod)
            except Exception as exc:
                errors.append(f"PID={mod.pid}: {exc}")
            finally:
                _kernel32.CloseHandle(h_proc)

        any_known_mpctx = bool(streams)

        # Pass 2A: Fast thread-stack scan across discovery targets first
        heap_candidates: List[
            Tuple[ProcessModuleInfo, LibmpvOffsets, bool, float, float, float]
        ] = []
        for mod in discovery_mods:
            prev = self._cache.get(mod.pid)
            same_mod = (
                prev is not None
                and prev[0] == mod.dll_base
                and prev[1] == mod.dll_size
            )
            is_brand_new = not same_mod
            if not is_brand_new and not force_rescan and any_known_mpctx:
                continue

            last_thread_scan = prev[5] if same_mod else 0.0
            last_heap_scan = prev[6] if same_mod else 0.0
            heap_backoff = prev[7] if same_mod else 6.0

            do_thread = is_brand_new or force_rescan or ((now - last_thread_scan) >= 5.0)
            do_heap_if_empty = is_brand_new or force_rescan or ((now - last_heap_scan) >= heap_backoff)
            if not do_thread and not do_heap_if_empty:
                continue

            h_proc = _kernel32.OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, mod.pid
            )
            if not h_proc:
                err = ctypes.get_last_error()
                errors.append(f"无法打开进程 PID={mod.pid} (错误码 {err})")
                continue

            try:
                offsets = prev[3] if same_mod else parse_libmpv_offsets(mod.dll_path)
                known_addrs: Dict[int, int] = {}
                if same_mod and prev[4]:
                    for addr, tid in prev[4].items():
                        if _is_valid_mpctx(
                            h_proc, addr, mod.dll_base, mod.dll_size, offsets
                        ):
                            known_addrs[addr] = tid

                if do_thread:
                    thread_addrs = _find_mpctx_via_threads(
                        h_proc, mod.pid, mod.dll_base, mod.dll_size, offsets
                    )
                    known_addrs.update(thread_addrs)
                    last_thread_scan = now

                if known_addrs:
                    self._cache[mod.pid] = (
                        mod.dll_base,
                        mod.dll_size,
                        mod.dll_path,
                        offsets,
                        dict(known_addrs),
                        last_thread_scan,
                        last_heap_scan,
                        6.0,
                    )
                    any_known_mpctx = True
                    for addr, tid in known_addrs.items():
                        streams.append(_read_mpctx_stream(h_proc, mod.pid, tid, addr, offsets))
                else:
                    self._cache[mod.pid] = (
                        mod.dll_base,
                        mod.dll_size,
                        mod.dll_path,
                        offsets,
                        {},
                        last_thread_scan,
                        last_heap_scan,
                        heap_backoff,
                    )
                    if do_heap_if_empty:
                        heap_candidates.append(
                            (mod, offsets, is_brand_new, last_thread_scan, last_heap_scan, heap_backoff)
                        )
            except Exception as exc:
                errors.append(f"PID={mod.pid}: {exc}")
            finally:
                _kernel32.CloseHandle(h_proc)

        # Pass 2B: Heap-scan fallback only if thread discovery found no MPContext (or force_rescan)
        if heap_candidates and (not any_known_mpctx or force_rescan):
            for mod, offsets, _is_brand_new, last_thread_scan, _last_heap_scan, heap_backoff in heap_candidates:
                if any_known_mpctx and not force_rescan:
                    continue
                h_proc = _kernel32.OpenProcess(
                    PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, mod.pid
                )
                if not h_proc:
                    err = ctypes.get_last_error()
                    errors.append(f"无法打开进程 PID={mod.pid} (错误码 {err})")
                    continue
                try:
                    heap_addrs = _find_mpctx_via_heap(
                        h_proc, mod.dll_base, mod.dll_size, offsets
                    )
                    next_backoff = 6.0 if heap_addrs else min(heap_backoff * 2.0, 30.0)
                    self._cache[mod.pid] = (
                        mod.dll_base,
                        mod.dll_size,
                        mod.dll_path,
                        offsets,
                        dict(heap_addrs),
                        last_thread_scan,
                        now,
                        next_backoff,
                    )
                    if heap_addrs:
                        any_known_mpctx = True
                        for addr, tid in heap_addrs.items():
                            streams.append(_read_mpctx_stream(h_proc, mod.pid, tid, addr, offsets))
                except Exception as exc:
                    errors.append(f"PID={mod.pid}: {exc}")
                finally:
                    _kernel32.CloseHandle(h_proc)

        sorted_streams = sort_streams(streams)
        return FloeSnapshot(
            process_found=True,
            pids=all_pids,
            streams=sorted_streams,
            error="; ".join(errors),
        )



# Macast 1.1 compatibility adapter. Upstream v0.8.0-floe.1 reader,
# without CherryPy or its watcher. Rust owns polling and history.
if __name__ == "__main__":
    import sys
    import json
    session = FloeReaderSession()
    for line in sys.stdin:
        try:
            data = session.poll().to_dict()
            print(json.dumps(data, allow_nan=False), flush=True)
        except Exception as exc:
            print(json.dumps({"error": str(exc), "state": "error"}), flush=True)
