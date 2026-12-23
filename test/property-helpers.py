#!/usr/bin/env python3
"""Property-based regression suite encoding historical shell and packaging bugs.

Uses a zero-dependency seeded PRNG, composable generators, and a minimal
counterexample shrinker. Override seed via BUG_PROP_SEED=<int>.
"""

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / 'scripts'
PACKAGING = ROOT / 'packaging'

BASE_SEED = int(os.environ['BUG_PROP_SEED']) if os.environ.get('BUG_PROP_SEED', '').isdigit() else 0x5EED0904


# ---------------------------------------------------------------------------
# Seeded PRNG, generators, and minimal-counterexample shrinker
# ---------------------------------------------------------------------------


class Rng:
    def __init__(self, prop_seed: int):
        self._r = random.Random((BASE_SEED ^ (prop_seed * 0x9E3779B1)) & 0xFFFFFFFFFFFFFFFF)

    def int(self, lo: int, hi: int) -> int:
        return self._r.randint(lo, hi)

    def bool(self) -> bool:
        return bool(self._r.getrandbits(1))

    def pick(self, seq):
        return seq[self._r.randrange(len(seq))]

    def alpha(self, lo: int, hi: int) -> str:
        chars = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ'
        return ''.join(self.pick(chars) for _ in range(self.int(lo, hi)))

    def lower(self, lo: int, hi: int) -> str:
        chars = 'abcdefghijklmnopqrstuvwxyz0123456789'
        return ''.join(self.pick(chars) for _ in range(self.int(lo, hi)))

    def hex(self, n: int, upper: bool = False) -> str:
        chars = '0123456789ABCDEF' if upper else '0123456789abcdef'
        return ''.join(self.pick(chars) for _ in range(n))

    def ident(self, lo: int, hi: int) -> str:
        chars = 'abcdefghijklmnopqrstuvwxyz0123456789_.-'
        first = self.pick('abcdefghijklmnopqrstuvwxyz')
        rest = ''.join(self.pick(chars) for _ in range(max(0, self.int(lo, hi) - 1)))
        return first + rest

    def mac_bytes(self):
        return [self.int(0, 255) for _ in range(6)]

    def format_mac(self, octets, sep, upper: bool):
        parts = [f'{b:02X}' if upper else f'{b:02x}' for b in octets]
        return (sep or '').join(parts)

    def printable_safe(self, lo: int, hi: int) -> str:
        chars = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 _-.:/+='
        return ''.join(self.pick(chars) for _ in range(self.int(lo, hi)))


def shrink_value(value):
    if isinstance(value, bool):
        return [False] if value else []
    if isinstance(value, int):
        if value == 0:
            return []
        out = [0]
        if value < 0:
            out.append(-value)
        half = int(value / 2)
        if half != 0 and half != value:
            out.append(half)
        toward = value - 1 if value > 0 else value + 1
        if toward != 0 and toward != half:
            out.append(toward)
        return out
    if isinstance(value, str):
        if not value:
            return []
        out = ['']
        if len(value) > 1:
            mid = len(value) // 2
            out.append(value[:mid])
            out.append(value[mid:])
            for i in range(min(len(value), 8)):
                out.append(value[:i] + value[i + 1:])
        return out
    if isinstance(value, list):
        if not value:
            return []
        out = [[]]
        if len(value) > 1:
            mid = len(value) // 2
            out.append(value[:mid])
            out.append(value[mid:])
        for i in range(min(len(value), 10)):
            out.append(value[:i] + value[i + 1:])
        for i in range(min(len(value), 6)):
            for cand in shrink_value(value[i])[:8]:
                copy = list(value)
                copy[i] = cand
                out.append(copy)
        return out
    if isinstance(value, tuple):
        return [tuple(c) for c in shrink_value(list(value)) if len(c) == len(value)]
    if isinstance(value, dict):
        out = []
        for k in list(value.keys()):
            if k == 'kind':
                continue
            for cand in shrink_value(value[k])[:10]:
                copy = dict(value)
                copy[k] = cand
                out.append(copy)
        return out
    return []


def shrink_int_min(value: int, lo: int):
    if value <= lo:
        return []
    out = [lo]
    mid = lo + (value - lo) // 2
    if lo < mid < value:
        out.append(mid)
    if value > lo + 1:
        out.append(value - 1)
    return out


def shrink_neg_int(value: int):
    if value >= -1:
        return []
    out = [-1]
    half = int(value / 2)
    if value < half < -1:
        out.append(half)
    if value < -2:
        out.append(value + 1)
    return out


def shrink_prefixed_str(prefix: str, value: str, suffix: str = '', min_len: int = 1):
    if not value.startswith(prefix) or not value.endswith(suffix):
        return []
    stem = value[len(prefix): len(value) - len(suffix) if suffix else len(value)]
    minimal = 'a' * min_len
    if len(stem) <= min_len:
        return [f'{prefix}{minimal}{suffix}'] if stem != minimal else []
    out = []
    if stem != minimal:
        out.append(f'{prefix}{minimal}{suffix}')
    half = max(min_len, len(stem) // 2)
    if half < len(stem):
        out.append(f'{prefix}{stem[:half]}{suffix}')
    one_less = stem[:-1]
    if one_less != minimal and len(one_less) != half:
        out.append(f'{prefix}{one_less}{suffix}')
    return out


def shrink_hex_fixed(value: str):
    zeros = '0' * len(value)
    out = []
    if value != zeros:
        out.append(zeros)
    for idx, ch in enumerate(value):
        if ch != '0':
            cand = value[:idx] + '0' + value[idx + 1:]
            if cand not in out:
                out.append(cand)
            if len(out) >= 4:
                break
    return out


def shrink_dict_fields(sample: dict, field_shrinkers: dict):
    out = []
    for key, shrink_fn in field_shrinkers.items():
        if key not in sample:
            continue
        for cand in list(shrink_fn(sample[key]))[:10]:
            if cand == sample[key]:
                continue
            copy = dict(sample)
            copy[key] = cand
            out.append(copy)
    return out


def shrink_counterexample(initial, initial_exc, predicate, shrink=None, domain=None):
    best = initial
    best_exc = initial_exc
    steps = 0
    while steps < 128:
        improved = False
        candidates = shrink(best) if shrink is not None else shrink_value(best)
        for candidate in candidates:
            if domain is not None and not domain(candidate):
                continue
            try:
                predicate(candidate)
            except Exception as exc:
                best = candidate
                best_exc = exc
                steps += 1
                improved = True
                break
        if not improved:
            break
    return best, best_exc, steps


passed_properties = 0
total_cases = 0


def check_property(name: str, seed: int, cases: int, generate, predicate, shrink=None, domain=None):
    global passed_properties, total_cases
    rng = Rng(seed)
    for idx in range(cases):
        sample = generate(rng)
        try:
            predicate(sample)
        except Exception as exc:
            minimal, min_exc, steps = shrink_counterexample(
                sample, exc, predicate, shrink=shrink, domain=domain
            )
            raise AssertionError(
                f"Property '{name}' failed at case {idx}/{cases} (seed={seed}, shrink_steps={steps})\n"
                f"Error: {min_exc}\n"
                f"Minimal counterexample: {minimal!r}\n"
                f"Original failing input: {sample!r}"
            ) from min_exc
        total_cases += 1
    passed_properties += 1


def load_py_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def run_cmd(args, env=None, cwd=None, timeout=10):
    merged = os.environ.copy()
    if env:
        for k, v in env.items():
            if v is None:
                merged.pop(k, None)
            else:
                merged[k] = str(v)
    return subprocess.run(
        args,
        env=merged,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )


def make_exec(path: Path, content: str):
    path.write_text(content, encoding='utf-8')
    path.chmod(0o755)


# ---------------------------------------------------------------------------
# 1. Shrinker self-check
# ---------------------------------------------------------------------------


def prop_shrinker_minimizes_counterexamples():
    global passed_properties, total_cases
    rng = Rng(1)
    for _ in range(64):
        n = rng.int(4, 24)
        vals = [rng.int(0, 100) for _ in range(n)]
        vals[rng.int(0, n - 1)] = rng.int(50, 200)
        sample = {'values': vals, 'noise': rng.alpha(4, 16)}

        def pred(d):
            if any(x >= 50 for x in d['values']):
                raise AssertionError('has >= 50')

        try:
            pred(sample)
        except AssertionError as exc:
            minimal, _, steps = shrink_counterexample(sample, exc, pred)
            assert steps > 0, 'shrinker must make progress'
            assert minimal['values'] == [50], f"expected [50], got {minimal['values']}"
            assert minimal['noise'] == '', f"expected empty noise, got {minimal['noise']!r}"
        total_cases += 1

    # Verify domain-preserving shrinkers stay inside bounds (e.g. negative ID -> -1, cap >= 16).
    neg_sample = {'kind': 0, 'ws_id': -73, 'cap': 192}

    def domain_pred(d):
        assert d['ws_id'] < 0 and d['cap'] >= 16, f'shrink left domain: {d}'
        raise AssertionError('forced')

    min_d, _, d_steps = shrink_counterexample(
        neg_sample,
        AssertionError('forced'),
        domain_pred,
        shrink=lambda d: shrink_dict_fields(d, {
            'ws_id': shrink_neg_int,
            'cap': lambda v: shrink_int_min(v, 16),
        }),
    )
    assert d_steps > 0 and min_d['ws_id'] == -1 and min_d['cap'] == 16
    passed_properties += 1


# ---------------------------------------------------------------------------
# 2. .audio-common runtime directory & lock file safety
# ---------------------------------------------------------------------------


def prop_audio_common_rejects_unsafe_runtime_and_locks():
    common = str(SCRIPTS / '.audio-common')

    def gen(rng):
        return {
            'kind': rng.int(0, 6),
            'bad_mode': rng.pick([0o777, 0o775, 0o730, 0o702, 0o720]),
            'lock_name': 'lock-' + rng.lower(3, 10),
            'trailing_slashes': rng.int(1, 3),
            'subshell': rng.bool(),
        }

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-common-') as td:
            base = Path(td)
            kind = c['kind']
            if kind == 0:
                # Safe private runtime dir -> lock acquisition (including subshell BASHPID) succeeds.
                rt = base / 'rt'
                rt.mkdir(mode=0o700)
                rt.chmod(0o700)
                body = (
                    f'source "{common}" && '
                    + ('(' if c['subshell'] else '')
                    + f'audio_prepare_private_runtime && audio_open_lock_path "$AUDIO_CONTROL_PRIVATE_RUNTIME_DIR/{c["lock_name"]}.lock" 9 && stat -c "%a" "$AUDIO_CONTROL_PRIVATE_RUNTIME_DIR/{c["lock_name"]}.lock"'
                    + (')' if c['subshell'] else '')
                )
                res = run_cmd(['bash', '-c', body], env={'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt)})
                assert res.returncode == 0, f'safe lock failed: {res.stderr}'
                assert res.stdout.strip() == '600', f'lock mode not 600: {res.stdout}'
            elif kind == 1:
                # Group/world-writable runtime dir rejected.
                rt = base / 'rt-bad'
                rt.mkdir(mode=0o700)
                rt.chmod(c['bad_mode'])
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_prepare_private_runtime'],
                    env={'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt)},
                )
                assert res.returncode != 0, f'accepted writable runtime dir {oct(c["bad_mode"])}'
            elif kind == 2:
                # Symlinked runtime dir WITH trailing slashes must still be rejected.
                real = base / 'real'
                real.mkdir(mode=0o700)
                real.chmod(0o700)
                link = base / 'rt-link'
                link.symlink_to(real)
                slashes = '/' * c['trailing_slashes']
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_prepare_private_runtime'],
                    env={'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': f'{link}{slashes}'},
                )
                assert res.returncode != 0, 'accepted symlinked runtime dir with trailing slashes'
            elif kind == 3:
                # Relative runtime dir rejected.
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_prepare_private_runtime'],
                    env={'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': f'rel/{c["lock_name"]}'},
                )
                assert res.returncode != 0, 'accepted relative runtime dir'
            elif kind == 4:
                # Pre-placed symlink lock file rejected.
                rt = base / 'rt'
                rt.mkdir(mode=0o700)
                rt.chmod(0o700)
                victim = base / 'victim'
                victim.write_text('keep')
                (rt / f'{c["lock_name"]}.lock').symlink_to(victim)
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_prepare_private_runtime && audio_open_lock_path "$AUDIO_CONTROL_PRIVATE_RUNTIME_DIR/{c["lock_name"]}.lock" 9'],
                    env={'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt)},
                )
                assert res.returncode != 0, 'accepted symlink lock file'
            elif kind == 5:
                # Pre-placed FIFO lock file rejected without blocking!
                rt = base / 'rt'
                rt.mkdir(mode=0o700)
                rt.chmod(0o700)
                os.mkfifo(rt / f'{c["lock_name"]}.lock', 0o600)
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_prepare_private_runtime && audio_open_lock_path "$AUDIO_CONTROL_PRIVATE_RUNTIME_DIR/{c["lock_name"]}.lock" 9'],
                    env={'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt)},
                    timeout=3,
                )
                assert res.returncode != 0, 'accepted FIFO lock file'
            else:
                # Pre-placed hardlinked lock file (nlink == 2) rejected.
                rt = base / 'rt'
                rt.mkdir(mode=0o700)
                rt.chmod(0o700)
                other = base / 'hardlink-peer'
                other.write_text('')
                os.link(other, rt / f'{c["lock_name"]}.lock')
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_prepare_private_runtime && audio_open_lock_path "$AUDIO_CONTROL_PRIVATE_RUNTIME_DIR/{c["lock_name"]}.lock" 9'],
                    env={'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt)},
                )
                assert res.returncode != 0, 'accepted hardlinked lock file'

    def shrink(c):
        return shrink_dict_fields(c, {
            'bad_mode': lambda m: [0o702] if m != 0o702 else [],
            'lock_name': lambda s: shrink_prefixed_str('lock-', s),
            'trailing_slashes': lambda n: shrink_int_min(n, 1),
            'subshell': lambda b: [False] if b else [],
        })

    check_property(
        'prop_audio_common_rejects_unsafe_runtime_and_locks', 2, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 3. Symlinked lock directory safety
# ---------------------------------------------------------------------------


def prop_symlinked_lock_directory_safety():
    common = str(SCRIPTS / '.audio-common')

    def gen(rng):
        return {
            'kind': rng.int(0, 4),
            'bad_mode': rng.pick([0o777, 0o775, 0o722]),
            'leaf': 'cfg-' + rng.lower(3, 8) + '.lock',
        }

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-symdir-') as td:
            base = Path(td)
            real = base / 'dotfiles'
            real.mkdir(mode=0o700)
            real.chmod(0o700)
            link = base / 'config-link'
            link.symlink_to(real)
            lock_via_link = link / c['leaf']
            kind = c['kind']
            if kind == 0:
                # Safe symlinked config dir -> succeeds, lock created in real target with 0600.
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_open_lock_path "{lock_via_link}" 9'],
                )
                assert res.returncode == 0, f'safe symlinked lock dir rejected: {res.stderr}'
                real_lock = real / c['leaf']
                assert real_lock.is_file() and not real_lock.is_symlink()
                assert (real_lock.stat().st_mode & 0o777) == 0o600
            elif kind == 1:
                # Symlinked dir pointing to writable non-sticky target -> rejected.
                real.chmod(c['bad_mode'])
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_open_lock_path "{lock_via_link}" 9'],
                )
                assert res.returncode != 0, 'accepted symlink to writable dir'
            elif kind == 2:
                # Symlink lock inside safe symlinked dir -> rejected.
                victim = base / 'v'
                victim.write_text('x')
                (real / c['leaf']).symlink_to(victim)
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_open_lock_path "{lock_via_link}" 9'],
                )
                assert res.returncode != 0, 'accepted symlink lock inside symlinked dir'
            elif kind == 3:
                # FIFO lock inside safe symlinked dir -> rejected without blocking.
                os.mkfifo(real / c['leaf'], 0o600)
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_open_lock_path "{lock_via_link}" 9'],
                    timeout=3,
                )
                assert res.returncode != 0, 'accepted FIFO lock inside symlinked dir'
            else:
                # Hardlink lock inside safe symlinked dir -> rejected.
                peer = base / 'peer'
                peer.write_text('')
                os.link(peer, real / c['leaf'])
                res = run_cmd(
                    ['bash', '-c', f'source "{common}" && audio_open_lock_path "{lock_via_link}" 9'],
                )
                assert res.returncode != 0, 'accepted hardlink lock inside symlinked dir'

    def shrink(c):
        return shrink_dict_fields(c, {
            'bad_mode': lambda m: [0o722] if m != 0o722 else [],
            'leaf': lambda s: shrink_prefixed_str('cfg-', s, '.lock'),
        })

    check_property('prop_symlinked_lock_directory_safety', 3, 64, gen, pred, shrink=shrink)


# ---------------------------------------------------------------------------
# 4. Bounded capture: producer status, size ceiling, NUL rejection
# ---------------------------------------------------------------------------


def prop_bounded_capture_producer_status_size_and_nul():
    common = str(SCRIPTS / '.audio-common')

    def gen(rng):
        cap = rng.int(16, 256)
        kind = rng.int(0, 3)
        payload = rng.printable_safe(1, min(cap - 1, 80)) + 'X'
        return {
            'cap': cap,
            'kind': kind,
            'payload': payload,
            'fail_code': rng.int(1, 125),
            'over_by': rng.int(1, 64),
            'nul_pos': rng.int(0, len(payload)),
        }

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-cap-') as td:
            rt = Path(td) / 'rt'
            rt.mkdir(mode=0o700)
            rt.chmod(0o700)
            data_file = Path(td) / 'in.bin'
            kind = c['kind']
            if kind == 0:
                # Valid payload <= cap preserved verbatim (even with pipefail OFF).
                raw = c['payload'][: c['cap']].encode('utf-8')
                data_file.write_bytes(raw)
                cmd = (
                    f'set +o pipefail; source "{common}"; '
                    f'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR="{rt}"; '
                    f'out=""; audio_capture_bounded out {c["cap"]} cat -- "{data_file}" && printf "%s" "$out"'
                )
                res = run_cmd(['bash', '-c', cmd])
                assert res.returncode == 0, f'valid capture failed: {res.stderr}'
                assert res.stdout.encode('utf-8') == raw
            elif kind == 1:
                # Failed producer rejected even without pipefail.
                raw = c['payload'][: c['cap']].encode('utf-8')
                data_file.write_bytes(raw)
                cmd = (
                    f'set +o pipefail; source "{common}"; '
                    f'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR="{rt}"; '
                    f'prod() {{ cat -- "{data_file}"; return {c["fail_code"]}; }}; '
                    f'out=""; audio_capture_bounded out {c["cap"]} prod'
                )
                res = run_cmd(['bash', '-c', cmd])
                assert res.returncode != 0, 'failed producer was silently accepted'
            elif kind == 2:
                # Oversized output (> cap) rejected rather than silently truncated.
                raw = b'A' * (c['cap'] + c['over_by'])
                data_file.write_bytes(raw)
                cmd = (
                    f'set +o pipefail; source "{common}"; '
                    f'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR="{rt}"; '
                    f'out=""; audio_capture_bounded out {c["cap"]} cat -- "{data_file}"'
                )
                res = run_cmd(['bash', '-c', cmd])
                assert res.returncode != 0, 'oversized capture was silently truncated'
            else:
                # Output containing a NUL byte rejected.
                body = c['payload'][: max(1, c['cap'] - 2)].encode('utf-8')
                pos = min(c['nul_pos'], len(body))
                data_file.write_bytes(body[:pos] + b'\x00' + body[pos:])
                cmd = (
                    f'set +o pipefail; source "{common}"; '
                    f'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR="{rt}"; '
                    f'out=""; audio_capture_bounded out {c["cap"]} cat -- "{data_file}"'
                )
                res = run_cmd(['bash', '-c', cmd])
                assert res.returncode != 0, 'NUL byte payload was accepted'

    def shrink(c):
        return shrink_dict_fields(c, {
            'cap': lambda v: shrink_int_min(v, 16),
            'payload': lambda s: shrink_prefixed_str('', s, 'X', min_len=1),
            'fail_code': lambda v: shrink_int_min(v, 1),
            'over_by': lambda v: shrink_int_min(v, 1),
            'nul_pos': lambda v: shrink_int_min(v, 0),
        })

    check_property(
        'prop_bounded_capture_producer_status_size_and_nul', 4, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 5. audio-preferences LRU eviction, strict MACs & schema guards
# ---------------------------------------------------------------------------


def prop_audio_preferences_lru_eviction_and_mac_validation():
    script = str(SCRIPTS / 'audio-preferences')

    def gen(rng):
        return {
            'kind': rng.int(0, 6),
            'companion_key': 'companion_' + rng.alpha(3, 10),
            'companion_val': rng.alpha(3, 12),
            'mac_octets': rng.mac_bytes(),
            'mac_sep': rng.pick([':', '-', '_', None]),
            'mac_upper': rng.bool(),
            'bad_mac': rng.pick([
                'zz:' + rng.hex(14),
                'not-a-mac-' + rng.hex(12),
                rng.hex(11),
                'aa:bb:cc:dd:ee:ff:00',
                'aa:bb:cc.dd:ee:ff',
            ]),
            'profile': 'a2dp-sink-' + rng.lower(2, 8),
            'future_ver': rng.int(2, 99),
            'extra_profiles': rng.int(128, 134),
        }

    def shrink_octets(octets):
        zeros = [0, 0, 0, 0, 0, 0]
        out = [zeros] if octets != zeros else []
        for idx, b in enumerate(octets):
            if b > 0:
                copy = list(octets)
                copy[idx] = 0
                if copy not in out:
                    out.append(copy)
        return out

    def shrink(c):
        return shrink_dict_fields(c, {
            'companion_key': lambda s: shrink_prefixed_str('companion_', s),
            'companion_val': lambda s: shrink_prefixed_str('', s, '', min_len=1),
            'mac_octets': shrink_octets,
            'mac_sep': lambda sep: [None] if sep is not None else [],
            'mac_upper': lambda b: [False] if b else [],
            'bad_mac': lambda s: ['00000000000'] if s != '00000000000' else [],
            'profile': lambda s: shrink_prefixed_str('a2dp-sink-', s),
            'future_ver': lambda v: shrink_int_min(v, 2),
            'extra_profiles': lambda v: shrink_int_min(v, 128),
        })

    def pred(c):
        octets = c['mac_octets']
        sep = c['mac_sep'] or ''
        parts = [f'{b:02X}' if c['mac_upper'] else f'{b:02x}' for b in octets]
        good_mac = sep.join(parts)
        canon_mac = ''.join(f'{b:02x}' for b in octets)
        with tempfile.TemporaryDirectory(prefix='audio-prop-pref-') as td:
            base = Path(td)
            pref = base / 'audio-preferences.json'
            env = {'OMARCHY_AUDIO_PREFERENCES_FILE': str(pref)}
            kind = c['kind']
            if kind == 0:
                # Valid set-profile normalizes MAC, preserves companion key, enforces 128-entry LRU.
                initial_profiles = {f'{i:012x}': f'prof-{i}' for i in range(c['extra_profiles'])}
                pref.write_text(json.dumps({
                    'version': 1,
                    c['companion_key']: c['companion_val'],
                    'defaults': {'output': 'alsa_output.a', 'input': ''},
                    'bluetoothProfiles': initial_profiles,
                }))
                res = run_cmd([script, 'set-profile', good_mac, c['profile']], env=env)
                assert res.returncode == 0, f'set-profile failed: {res.stderr}'
                saved = json.loads(pref.read_text())
                assert saved[c['companion_key']] == c['companion_val'], 'companion key dropped'
                bps = saved['bluetoothProfiles']
                assert len(bps) == 128, f'expected 128 profiles, got {len(bps)}'
                assert bps.get(canon_mac) == c['profile'], 'new profile missing'
                assert list(bps.keys())[-1] == canon_mac, 'new profile not newest'
            elif kind == 1:
                # Invalid MAC rejected; existing file preserved untouched.
                pref.write_text('{"version":1,"defaults":{"output":"keep","input":""},"bluetoothProfiles":{}}\n')
                res = run_cmd([script, 'set-profile', c['bad_mac'], c['profile']], env=env)
                assert res.returncode != 0, f'accepted bad MAC {c["bad_mac"]}'
                assert json.loads(pref.read_text())['defaults']['output'] == 'keep'
            elif kind == 2:
                # Future schema version rejected without overwriting.
                orig = json.dumps({'version': c['future_ver'], 'keep': True}) + '\n'
                pref.write_text(orig)
                res = run_cmd([script, 'set-default', 'output', 'sink-a'], env=env)
                assert res.returncode != 0, 'accepted future schema version'
                assert pref.read_text() == orig
            elif kind == 3:
                # Float version 1.0 rejected without overwriting.
                orig = '{"version":1.0,"defaults":{"output":"a","input":""}}\n'
                pref.write_text(orig)
                res = run_cmd([script, 'show'], env=env)
                assert res.returncode != 0, 'accepted float version 1.0'
                assert pref.read_text() == orig
            elif kind == 4:
                # Multi-document JSON rejected without overwriting.
                orig = '{"version":1}{"version":1}\n'
                pref.write_text(orig)
                res = run_cmd([script, 'show'], env=env)
                assert res.returncode != 0, 'accepted multi-doc JSON'
                assert pref.read_text() == orig
            elif kind == 5:
                # Symlink target file rejected without modifying victim.
                victim = base / 'victim.json'
                victim.write_text('ORIGINAL')
                pref.symlink_to(victim)
                res = run_cmd([script, 'set-default', 'output', 'sink-a'], env=env)
                assert res.returncode != 0, 'accepted symlink preferences file'
                assert victim.read_text() == 'ORIGINAL'
            else:
                # Relative path or extra CLI args rejected.
                res1 = run_cmd([script, 'show'], env={'OMARCHY_AUDIO_PREFERENCES_FILE': 'relative/pref.json'})
                res2 = run_cmd([script, 'show', 'extra-arg'], env=env)
                assert res1.returncode != 0 and res2.returncode != 0

    check_property(
        'prop_audio_preferences_lru_eviction_and_mac_validation', 5, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 6. audio-app-rules jq parity, pendingDefaultRoutes & \A...\z safety
# ---------------------------------------------------------------------------


def prop_audio_app_rules_jq_parity_and_safety():
    script = str(SCRIPTS / 'audio-app-rules')

    def gen(rng):
        return {
            'kind': rng.int(0, 5),
            'app': rng.alpha(3, 10),
            'direction': rng.pick(['playback', 'recording']),
            'target': 'sink.' + rng.ident(3, 10),
            'companion_key': 'ext_' + rng.alpha(3, 8),
            'companion_val': rng.alpha(3, 12),
            'group_id': rng.hex(16),
            'rule_count': rng.int(65, 76),
            'future_ver': rng.int(2, 50),
        }

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-rules-') as td:
            base = Path(td)
            rules_file = base / 'audio-rules.json'
            env = {'OMARCHY_AUDIO_RULES_FILE': str(rules_file)}
            kind = c['kind']
            app_low = c['app'].lower()
            if kind == 0:
                # del-app on nonexistent rule does NOT add pendingDefaultRoutes;
                # set-app then del-app DOES add it; second set-app clears it!
                res0 = run_cmd([script, 'del-app', c['app'], c['direction']], env=env)
                assert res0.returncode == 0, res0.stderr
                data0 = json.loads(rules_file.read_text())
                assert 'pendingDefaultRoutes' not in data0, 'nonexistent del-app created pending entry'

                res1 = run_cmd([script, 'set-app', c['app'], c['direction'], c['target']], env=env)
                assert res1.returncode == 0, res1.stderr
                res2 = run_cmd([script, 'del-app', c['app'], c['direction']], env=env)
                assert res2.returncode == 0, res2.stderr
                data2 = json.loads(rules_file.read_text())
                pending = data2.get('pendingDefaultRoutes', [])
                assert {'app': app_low, 'direction': c['direction']} in pending

                res3 = run_cmd([script, 'set-app', c['app'], c['direction'], c['target']], env=env)
                assert res3.returncode == 0, res3.stderr
                data3 = json.loads(rules_file.read_text())
                assert 'pendingDefaultRoutes' not in data3, 'set-app did not clear pendingDefaultRoutes'
            elif kind == 1:
                # Multiline group ID must be rejected by \A...\z,
                # non-string fields in clean() must not crash jq, companion keys preserved.
                raw = {
                    'version': 1,
                    c['companion_key']: c['companion_val'],
                    'appRules': [
                        {'app': 12345, 'direction': 'playback', 'target': 'sink-a'},
                        {'app': c['app'], 'direction': c['direction'], 'target': c['target']},
                    ],
                    'outputGroups': [
                        {
                            'id': c['group_id'] + '\n' + 'extra',
                            'name': 'Bad Multiline',
                            'sink': 'omarchy_audio_group_' + c['group_id'] + '\nextra',
                            'members': ['alsa_output.a', 'alsa_output.b'],
                        },
                        {
                            'id': c['group_id'],
                            'name': 999,
                            'sink': 'omarchy_audio_group_' + c['group_id'],
                            'members': ['alsa_output.a', 'alsa_output.b'],
                        },
                    ],
                    'devices': {'aliases': {'sink-a': 42}, 'favorites': [], 'hidden': []},
                }
                rules_file.write_text(json.dumps(raw))
                res = run_cmd([script, 'show'], env=env)
                assert res.returncode == 0, f'show crashed on dirty input: {res.stderr}'
                shown = json.loads(res.stdout)
                assert shown[c['companion_key']] == c['companion_val'], 'companion key lost'
                assert shown['outputGroups'] == [], f'invalid groups survived: {shown["outputGroups"]}'
                assert len(shown['appRules']) == 1 and shown['appRules'][0]['app'] == app_low
            elif kind == 2:
                # 64-entry unique_last cap retains newest rules and favorites.
                raw = {
                    'version': 1,
                    'appRules': [
                        {'app': f'app-{i}', 'direction': 'playback', 'target': 'sink-a'}
                        for i in range(c['rule_count'])
                    ],
                    'devices': {
                        'aliases': {},
                        'favorites': [f'sink-{i}' for i in range(c['rule_count'])],
                        'hidden': [],
                    },
                }
                rules_file.write_text(json.dumps(raw))
                res = run_cmd([script, 'show'], env=env)
                assert res.returncode == 0, res.stderr
                shown = json.loads(res.stdout)
                assert len(shown['appRules']) == 64
                assert shown['appRules'][-1]['app'] == f'app-{c["rule_count"] - 1}'
                assert len(shown['devices']['favorites']) == 64
                assert shown['devices']['favorites'][-1] == f'sink-{c["rule_count"] - 1}'
            elif kind == 3:
                # Future schema version or float 1.0 rejected without overwriting.
                orig = json.dumps({'version': c['future_ver']}) + '\n'
                rules_file.write_text(orig)
                res = run_cmd([script, 'set-app', c['app'], c['direction'], c['target']], env=env)
                assert res.returncode != 0
                assert rules_file.read_text() == orig
            elif kind == 4:
                # Symlink target rejected without overwriting victim.
                victim = base / 'victim.json'
                victim.write_text('UNTOUCHED')
                rules_file.symlink_to(victim)
                res = run_cmd([script, 'set-app', c['app'], c['direction'], c['target']], env=env)
                assert res.returncode != 0
                assert victim.read_text() == 'UNTOUCHED'
            else:
                # Relative path & multi-doc JSON rejected.
                r1 = run_cmd([script, 'show'], env={'OMARCHY_AUDIO_RULES_FILE': 'rel/rules.json'})
                rules_file.write_text('{"version":1}{"version":1}\n')
                r2 = run_cmd([script, 'show'], env=env)
                assert r1.returncode != 0 and r2.returncode != 0

    def shrink(c):
        return shrink_dict_fields(c, {
            'app': lambda s: shrink_prefixed_str('', s, '', min_len=1),
            'direction': lambda d: ['playback'] if d != 'playback' else [],
            'target': lambda s: shrink_prefixed_str('sink.', s),
            'companion_key': lambda s: shrink_prefixed_str('ext_', s),
            'companion_val': lambda s: shrink_prefixed_str('', s, '', min_len=1),
            'group_id': shrink_hex_fixed,
            'rule_count': lambda v: shrink_int_min(v, 65),
            'future_ver': lambda v: shrink_int_min(v, 2),
        })

    check_property(
        'prop_audio_app_rules_jq_parity_and_safety', 6, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 7. audio-menu-entry JSONC round-trip & comment/neighbor preservation
# ---------------------------------------------------------------------------


def prop_audio_menu_entry_jsonc_roundtrip_and_preservation():
    script = str(SCRIPTS / 'audio-menu-entry')

    def gen(rng):
        return {
            'kind': rng.int(0, 5),
            'key1': 'setup.' + rng.lower(3, 8),
            'key2': 'tools.' + rng.lower(3, 8),
            'url': 'https://example.com/' + rng.lower(3, 10) + '//path/*not-comment*/',
            'comment': 'user note ' + rng.alpha(3, 12),
            'trailing_comma': rng.bool(),
            'crlf': rng.bool(),
            'same_line_close': rng.bool(),
        }

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-menu-') as td:
            base = Path(td)
            menu = base / 'omarchy-menu.jsonc'
            env = {
                'AUDIO_CONTROL_MENU_FILE': str(menu),
                'AUDIO_CONTROL_SKIP_MENU_REFRESH': '1',
            }
            nl = '\r\n' if c['crlf'] else '\n'
            kind = c['kind']
            if kind == 0:
                # Rich JSONC with line comments, block comments, URLs inside strings,
                # optional trailing commas, LF/CRLF, optional same-line closing brace.
                tc = ',' if c['trailing_comma'] else ''
                close_part = f'  "{c["key2"]}": {{"label": "Two", "url": "{c["url"]}"}}{tc} }}' if c['same_line_close'] else (
                    f'  "{c["key2"]}": {{"label": "Two", "url": "{c["url"]}"}}{tc}{nl}}}'
                )
                original = (
                    f'// {c["comment"]}{nl}'
                    f'{{{nl}'
                    f'  /* block {c["comment"]} */{nl}'
                    f'  "{c["key1"]}": {{"label": "One"}},{nl}'
                    f'{close_part}{nl}'
                )
                menu.write_bytes(original.encode('utf-8'))
                r_ins = run_cmd([script, 'install'], env=env)
                assert r_ins.returncode == 0, f'install failed: {r_ins.stderr}'
                installed = menu.read_text(encoding='utf-8')
                assert '"setup.audio"' in installed
                assert c['comment'] in installed and c['url'] in installed
                # Idempotent second install does not duplicate setup.audio.
                r_ins2 = run_cmd([script, 'install'], env=env)
                assert r_ins2.returncode == 0, r_ins2.stderr
                assert menu.read_text(encoding='utf-8').count('"setup.audio"') == 1
                # Remove restores clean JSONC preserving user comments and both keys.
                r_rem = run_cmd([script, 'remove'], env=env)
                assert r_rem.returncode == 0, f'remove failed: {r_rem.stderr}'
                after = menu.read_text(encoding='utf-8')
                assert '"setup.audio"' not in after
                assert '// Added by ssupt.audio-control' not in after
                assert c['key1'] in after and c['key2'] in after
                assert c['comment'] in after and c['url'] in after
                # Resulting file must still be accepted by install again (valid JSONC!).
                r_re = run_cmd([script, 'install'], env=env)
                assert r_re.returncode == 0, f're-install after remove failed: {r_re.stderr}'
            elif kind == 1:
                # Escaped duplicate key "setup\u002eaudio" must NOT cause a second setup.audio!
                menu.write_text('{\n  "setup\\u002eaudio": {"label": "Custom"}\n}\n')
                res = run_cmd([script, 'install'], env=env)
                assert res.returncode == 0, res.stderr
                text = menu.read_text()
                assert '"setup.audio"' not in text, 'created duplicate setup.audio alongside escaped key'
            elif kind == 2:
                # Missing file -> install creates valid JSONC, remove cleans up entry cleanly.
                r1 = run_cmd([script, 'install'], env=env)
                assert r1.returncode == 0, r1.stderr
                assert '"setup.audio"' in menu.read_text()
                r2 = run_cmd([script, 'remove'], env=env)
                assert r2.returncode == 0, r2.stderr
                assert '"setup.audio"' not in menu.read_text()
            elif kind == 3:
                # Orphan marker comment (not immediately preceding setup.audio) is NOT removed recklessly.
                menu.write_text(
                    '{\n  // Added by ssupt.audio-control\n'
                    f'  "{c["key1"]}": {{"label": "Mine"}}\n}}\n'
                )
                r = run_cmd([script, 'remove'], env=env)
                assert r.returncode == 0, r.stderr
                assert c['key1'] in menu.read_text()
            elif kind == 4:
                # Symlink target rejected without touching victim.
                victim = base / 'victim.jsonc'
                victim.write_text('{"keep": 1}\n')
                menu.symlink_to(victim)
                r = run_cmd([script, 'install'], env=env)
                assert r.returncode != 0, 'accepted symlink menu file'
                assert victim.read_text() == '{"keep": 1}\n'
            else:
                # Invalid JSONC (concatenated root docs or syntax error) rejected without corrupting.
                orig = '{"a": 1}{"b": 2}\n'
                menu.write_text(orig)
                r = run_cmd([script, 'install'], env=env)
                assert r.returncode != 0, 'accepted concatenated JSONC root documents'
                assert menu.read_text() == orig

    def shrink(c):
        return shrink_dict_fields(c, {
            'key1': lambda s: [k for k in shrink_prefixed_str('setup.', s) if k != 'setup.audio'],
            'key2': lambda s: shrink_prefixed_str('tools.', s),
            'url': lambda s: shrink_prefixed_str('https://example.com/', s, '//path/*not-comment*/'),
            'comment': lambda s: shrink_prefixed_str('user note ', s),
            'trailing_comma': lambda b: [False] if b else [],
            'crlf': lambda b: [False] if b else [],
            'same_line_close': lambda b: [False] if b else [],
        })

    check_property(
        'prop_audio_menu_entry_jsonc_roundtrip_and_preservation', 7, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 8. audio-speaker-test channel clamping & sink uniqueness
# ---------------------------------------------------------------------------


def prop_speaker_test_channel_clamp_and_sink_uniqueness():
    script = str(SCRIPTS / 'audio-speaker-test')

    def gen(rng):
        return {
            'kind': rng.int(0, 5),
            'sink': 'alsa_output.' + rng.ident(3, 12),
            'small_ch': rng.int(1, 8),
            'large_ch': rng.pick([
                rng.int(9, 512),
                9223372036854775808,  # > i64::MAX overflow
                99999999999999999999,
            ]),
            'zero_str': rng.pick(['0', '00', '00000']),
        }

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-spk-') as td:
            base = Path(td)
            rt = base / 'rt'
            rt.mkdir(mode=0o700)
            rt.chmod(0o700)
            bin_dir = base / 'bin'
            bin_dir.mkdir(mode=0o755)
            invoked = base / 'speaker-args.txt'
            make_exec(
                bin_dir / 'speaker-test',
                f'#!/bin/bash\nprintf "%s\\n" "$@" > "{invoked}"\n',
            )
            kind = c['kind']
            if kind == 0:
                sinks = [{'name': c['sink'], 'sample_specification': f's16le {c["small_ch"]}ch 48000Hz'}]
                expected_ch = str(c['small_ch'])
            elif kind == 1:
                sinks = [{'name': c['sink'], 'sample_specification': f'float32le {c["large_ch"]}ch 48000Hz'}]
                expected_ch = '8'
            elif kind == 2:
                sinks = [{'name': c['sink'], 'sample_specification': f's16le {c["zero_str"]}ch 48000Hz'}]
                expected_ch = None
            elif kind == 3:
                # Duplicate sink names -> ambiguous, must fail without starting speaker-test.
                sinks = [
                    {'name': c['sink'], 'sample_specification': 's16le 2ch 48000Hz'},
                    {'name': c['sink'], 'sample_specification': 's16le 2ch 48000Hz'},
                ]
                expected_ch = None
            elif kind == 4:
                # Absent sink -> exit 2 without starting speaker-test.
                sinks = [{'name': 'other_sink', 'sample_specification': 's16le 2ch 48000Hz'}]
                expected_ch = None
            else:
                #.monitor sink name -> rejected immediately before calling speaker-test.
                sinks = [{'name': c['sink'] + '.monitor', 'sample_specification': 's16le 2ch 48000Hz'}]
                expected_ch = None

            sinks_file = base / 'sinks.json'
            sinks_file.write_text(json.dumps(sinks))
            make_exec(bin_dir / 'pactl', f'#!/bin/bash\ncat -- "{sinks_file}"\n')
            env = {
                'PATH': f'{bin_dir}:{os.environ["PATH"]}',
                'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt),
            }
            arg_sink = c['sink'] + '.monitor' if kind == 5 else c['sink']
            res = run_cmd([script, arg_sink], env=env)
            if expected_ch is not None:
                assert res.returncode == 0, f'speaker-test failed: {res.stderr}'
                args = invoked.read_text().splitlines()
                assert '-c' in args and args[args.index('-c') + 1] == expected_ch, f'wrong channels: {args}'
            else:
                assert res.returncode != 0, f'invalid sink/channels accepted for kind={kind}'
                assert not invoked.exists(), 'speaker-test was launched despite invalid input'

    def shrink(c):
        return shrink_dict_fields(c, {
            'sink': lambda s: shrink_prefixed_str('alsa_output.', s),
            'small_ch': lambda v: shrink_int_min(v, 1),
            'large_ch': lambda v: shrink_int_min(v, 9),
            'zero_str': lambda s: ['0'] if s != '0' else [],
        })

    check_property(
        'prop_speaker_test_channel_clamp_and_sink_uniqueness', 8, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 9. Strict helper CLI, audio-bluetooth-default-compat wrapper delegation &
#    audio-recovery exit codes / no env override
# ---------------------------------------------------------------------------


def prop_strict_helper_cli_and_recovery_exit_codes():
    def gen(rng):
        bad_dir = rng.alpha(3, 8)
        if bad_dir in ('output', 'input'):
            bad_dir = 'invalid'
        extra_arg = rng.alpha(2, 10)
        if extra_arg == 'run':
            extra_arg = 'extra'
        return {
            'kind': rng.int(0, 5),
            'exit_code': rng.int(1, 250),
            'extra_arg': extra_arg,
            'bad_dir': bad_dir,
            'compat_dir': rng.pick(['output', 'input']),
            'compat_id': rng.int(1, 99999),
            'compat_node': 'bluez_output.' + rng.ident(3, 10),
            'compat_prev': 'alsa_output.' + rng.ident(3, 10) if rng.bool() else '',
            'compat_build_id': rng.hex(64),
        }

    def shrink(c):
        return shrink_dict_fields(c, {
            'exit_code': lambda v: shrink_int_min(v, 1),
            'extra_arg': lambda s: [x for x in shrink_prefixed_str('', s, '', min_len=1) if x != 'run'],
            'bad_dir': lambda s: [x for x in shrink_prefixed_str('', s, '', min_len=1) if x not in ('output', 'input')],
            'compat_dir': lambda d: ['output'] if d != 'output' else [],
            'compat_id': lambda v: shrink_int_min(v, 1),
            'compat_node': lambda s: shrink_prefixed_str('bluez_output.', s),
            'compat_prev': lambda s: [''] if s else [],
            'compat_build_id': shrink_hex_fixed,
        })

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-cli-') as td:
            base = Path(td)
            rt = base / 'rt'
            rt.mkdir(mode=0o700)
            rt.chmod(0o700)
            bin_dir = base / 'bin'
            bin_dir.mkdir(mode=0o755)
            kind = c['kind']
            if kind == 0:
                # audio-recovery --run preserves exact exit code and ignores env override vars.
                evil = base / 'evil.marker'
                evil_cmd = base / 'evil.sh'
                make_exec(evil_cmd, f'#!/bin/bash\ntouch "{evil}"\nexit 0\n')
                make_exec(bin_dir / 'omarchy-restart-audio', f'#!/bin/bash\nexit {c["exit_code"]}\n')
                res = run_cmd(
                    [str(SCRIPTS / 'audio-recovery'), '--run'],
                    env={
                        'PATH': f'{bin_dir}:{os.environ["PATH"]}',
                        'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt),
                        'AUDIO_CONTROL_RECOVERY_COMMAND': str(evil_cmd),
                        'AUDIO_CONTROL_RECOVERY_LAUNCHER': str(evil_cmd),
                    },
                )
                assert res.returncode == c['exit_code'], f'expected {c["exit_code"]}, got {res.returncode}'
                assert not evil.exists(), 'AUDIO_CONTROL_RECOVERY_* env override was honored!'
            elif kind == 1:
                # Extra CLI args rejected across all strict helpers.
                for cmd in [
                    [str(SCRIPTS / 'audio-speaker-test'), 'sink-a', c['extra_arg']],
                    [str(SCRIPTS / 'audio-recovery'), '--run', c['extra_arg']],
                    [str(SCRIPTS / 'prepare-advanced-window'), c['extra_arg']],
                    [str(SCRIPTS / 'place-advanced-window'), c['extra_arg']],
                ]:
                    res = run_cmd(cmd)
                    assert res.returncode != 0, f'extra arg accepted by {cmd}'
            elif kind == 2:
                # audio-bluetooth-default-compat rejects invalid direction or non-numeric node_id.
                r1 = run_cmd([str(SCRIPTS / 'audio-bluetooth-default-compat'), c['bad_dir'], '10', 'sink'])
                r2 = run_cmd([str(SCRIPTS / 'audio-bluetooth-default-compat'), 'output', 'abc', 'sink'])
                r3 = run_cmd([str(SCRIPTS / 'audio-bluetooth-default-compat'), 'output', '10'])
                assert r1.returncode == 2 and r2.returncode == 2 and r3.returncode == 2
            elif kind == 3:
                # audio-recovery with unknown flag rejected.
                res = run_cmd([str(SCRIPTS / 'audio-recovery'), '--' + c['extra_arg']])
                assert res.returncode != 0
            elif kind == 4:
                # audio-recovery default mode passes quoted --run to launcher, ignoring env override.
                out_file = base / 'launched.txt'
                make_exec(bin_dir / 'omarchy-restart-audio', '#!/bin/bash\nexit 0\n')
                make_exec(
                    bin_dir / 'omarchy-launch-floating-terminal-with-presentation',
                    f'#!/bin/bash\nprintf "%s\\n" "$@" > "{out_file}"\n',
                )
                res = run_cmd(
                    [str(SCRIPTS / 'audio-recovery')],
                    env={
                        'PATH': f'{bin_dir}:{os.environ["PATH"]}',
                        'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt),
                        'AUDIO_CONTROL_RECOVERY_LAUNCHER': '/bin/false',
                    },
                )
                assert res.returncode == 0, res.stderr
                launched = out_file.read_text().strip()
                assert launched.endswith('--run'), f'unexpected launch command: {launched}'
            else:
                # Commit c822e48: audio-bluetooth-default-compat must delegate through
                # $script_dir/audio-service rather than../bin/omarchy-audio-service directly.
                plugin = base / 'plugin'
                pscripts = plugin / 'scripts'
                pscripts.mkdir(parents=True)
                pbin = plugin / 'bin'
                pbin.mkdir()
                shutil.copy2(SCRIPTS / 'audio-bluetooth-default-compat', pscripts / 'audio-bluetooth-default-compat')
                (plugin / 'backend-release.json').write_text(json.dumps({'buildId': c['compat_build_id']}))
                captured = base / 'compat-args.json'
                make_exec(
                    pscripts / 'audio-service',
                    f'#!/usr/bin/env python3\nimport json, pathlib, sys\npathlib.Path({str(captured)!r}).write_text(json.dumps(sys.argv[1:]))\n',
                )
                make_exec(
                    pbin / 'omarchy-audio-service',
                    '#!/bin/bash\necho "direct bin invocation forbidden" >&2\nexit 99\n',
                )
                args = [
                    str(pscripts / 'audio-bluetooth-default-compat'),
                    c['compat_dir'],
                    str(c['compat_id']),
                    c['compat_node'],
                ]
                if c['compat_prev']:
                    args.append(c['compat_prev'])
                res = run_cmd(args, env={'XDG_RUNTIME_DIR': str(rt)})
                assert res.returncode == 0, f'compat wrapper failed: {res.stderr}'
                argv = json.loads(captured.read_text())
                expected_sock = str(rt / 'omarchy-audio-control' / f'backend-{c["compat_build_id"][:24]}.sock')
                assert argv[:4] == ['--socket', expected_sock, '--request', 'default.compat'], argv
                payload = json.loads(argv[4])
                assert payload == {
                    'direction': c['compat_dir'],
                    'id': c['compat_id'],
                    'name': c['compat_node'],
                    'previous': c['compat_prev'],
                }

    check_property(
        'prop_strict_helper_cli_and_recovery_exit_codes', 9, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 10. place-advanced-window accepts negative special workspace IDs
# ---------------------------------------------------------------------------


def prop_place_advanced_window_special_workspace_ids():
    script = str(SCRIPTS / 'place-advanced-window')

    def gen(rng):
        kind = rng.int(0, 3)
        if kind == 0:
            ws_id = -rng.int(1, 99)  # special workspace (negative ID!)
        elif kind == 1:
            ws_id = rng.int(1, 99)
        elif kind == 2:
            ws_id = 0
        else:
            ws_id = rng.pick(['', 'special', '1.5', None])
        return {
            'kind': kind,
            'ws_id': ws_id,
            'win_ws': rng.int(-20, 20),
            'floating': rng.bool(),
            'addr': '0x' + rng.hex(8),
        }

    def shrink(c):
        kind = c['kind']

        def shrink_ws_id(val):
            if kind == 0:
                return shrink_neg_int(val)
            if kind == 1:
                return shrink_int_min(val, 1)
            if kind == 2:
                return []
            return [''] if val != '' else []

        return shrink_dict_fields(c, {
            'ws_id': shrink_ws_id,
            'win_ws': shrink_value,
            'floating': lambda b: [False] if b else [],
            'addr': lambda s: ['0x' + h for h in shrink_hex_fixed(s[2:])] if s.startswith('0x') else [],
        })

    def pred(c):
        ws_id = c['ws_id']
        valid = isinstance(ws_id, int) and not isinstance(ws_id, bool) and ws_id != 0
        with tempfile.TemporaryDirectory(prefix='audio-prop-hypr-') as td:
            base = Path(td)
            bin_dir = base / 'bin'
            bin_dir.mkdir(mode=0o755)
            log_file = base / 'dispatches.log'
            ws_file = base / 'ws.json'
            clients_file = base / 'clients.json'
            ws_file.write_text(json.dumps({'id': ws_id}))
            clients_file.write_text(json.dumps([{
                'class': 'org.quickshell',
                'title': 'Advanced Audio Control',
                'address': c['addr'],
                'floating': c['floating'],
                'workspace': {'id': c['win_ws']},
            }]))
            make_exec(
                bin_dir / 'hyprctl',
                f'''#!/bin/bash
if [[ $1 == activeworkspace ]]; then cat -- "{ws_file}"
elif [[ $1 == clients ]]; then cat -- "{clients_file}"
elif [[ $1 == dispatch ]]; then printf "%s\\n" "$2" >> "{log_file}"
else exit 1; fi
''',
            )
            res = run_cmd(
                [script],
                env={'PATH': f'{bin_dir}:{os.environ["PATH"]}'},
            )
            if valid:
                assert res.returncode == 0, f'valid workspace {ws_id} failed: {res.stderr}'
                lines = log_file.read_text().splitlines()
                moved = any('hl.dsp.window.move' in ln and f'"{ws_id}"' in ln for ln in lines)
                assert moved == (str(c['win_ws']) != str(ws_id))
                floated = any('hl.dsp.window.float' in ln for ln in lines)
                assert floated == (not c['floating'])
                assert any('hl.dsp.focus' in ln for ln in lines)
            else:
                assert res.returncode != 0, f'invalid workspace {ws_id!r} accepted'
                assert not log_file.exists()

    check_property(
        'prop_place_advanced_window_special_workspace_ids', 10, 64, gen, pred, shrink=shrink
    )


# ---------------------------------------------------------------------------
# 11. audio-rust-backend installer preserves user edits & validates paths
# ---------------------------------------------------------------------------


def prop_rust_backend_installer_preserves_edits_and_validates_paths():
    script = str(SCRIPTS / 'audio-rust-backend')

    def gen(rng):
        return {
            'kind': rng.int(0, 4),
            'bad_stage': rng.pick([
                'relative/stage',
                '/',
                '/tmp/foo/../bar',
                '/tmp/foo/./bar',
                '/tmp/foo/..',
                '/tmp/foo/.',
            ]),
            'custom_note': '# user custom ' + rng.alpha(4, 16),
            'orig_enable': rng.pick(['enabled', 'enabled-runtime', 'disabled']),
            'orig_active': rng.pick(['active', 'inactive']),
            'extra_releases': rng.int(2, 4),
        }

    def make_mock_systemctl(bin_path: Path, state_file: Path, log_file: Path):
        make_exec(
            bin_path,
            f'''#!/usr/bin/env python3
import json, pathlib, sys
sf = pathlib.Path({str(state_file)!r})
lf = pathlib.Path({str(log_file)!r})
st = json.loads(sf.read_text()) if sf.exists() else {{}}
args = sys.argv[1:]
with lf.open('a') as f:
    f.write(' '.join(args) + '\\n')
cmd = args[0] if args else ''
if cmd == 'daemon-reload':
    sys.exit(0)
if cmd == 'is-enabled':
    unit = args[-1]
    en = st.get(unit, {{}}).get('enable', 'disabled')
    print(en)
    sys.exit(0 if en.startswith('enabled') else 1)
if cmd == 'is-active':
    unit = args[-1]
    act = st.get(unit, {{}}).get('active', 'inactive')
    sys.exit(0 if act == 'active' else 3)
if cmd == 'enable':
    unit = args[-1]
    u = st.setdefault(unit, {{'enable': 'disabled', 'active': 'inactive'}})
    u['enable'] = 'enabled-runtime' if '--runtime' in args else 'enabled'
    if '--now' in args:
        u['active'] = 'active'
    sf.write_text(json.dumps(st))
    sys.exit(0)
if cmd == 'disable':
    unit = args[-1]
    u = st.setdefault(unit, {{'enable': 'disabled', 'active': 'inactive'}})
    u['enable'] = 'disabled'
    if '--now' in args:
        u['active'] = 'inactive'
    sf.write_text(json.dumps(st))
    sys.exit(0)
if cmd in ('start', 'restart'):
    unit = args[-1]
    u = st.setdefault(unit, {{'enable': 'disabled', 'active': 'inactive'}})
    u['active'] = 'active'
    sf.write_text(json.dumps(st))
    sys.exit(0)
if cmd == 'stop':
    unit = args[-1]
    u = st.setdefault(unit, {{'enable': 'disabled', 'active': 'inactive'}})
    u['active'] = 'inactive'
    sf.write_text(json.dumps(st))
    sys.exit(0)
sys.exit(0)
''',
        )

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-inst-') as td:
            base = Path(td)
            rt = base / 'rt'
            rt.mkdir(mode=0o700)
            rt.chmod(0o700)
            fake_bin = base / 'fake-service'
            make_exec(fake_bin, '#!/bin/bash\nexit 0\n')
            stage = base / 'stage'
            stage.mkdir(mode=0o755)
            mock_ctl = base / 'mock-systemctl'
            state_file = base / 'ctl-state.json'
            log_file = base / 'ctl.log'
            make_mock_systemctl(mock_ctl, state_file, log_file)
            env = {
                'AUDIO_CONTROL_PRIVATE_RUNTIME_DIR': str(rt),
                'AUDIO_BACKEND_STAGE_SYSTEMCTL': str(mock_ctl),
            }
            unit_dir = stage / '.config/systemd/user'
            libexec = stage / '.local/libexec/omarchy-audio-control'
            svc_unit = unit_dir / 'omarchy-audio-control.service'
            sock_unit = unit_dir / 'omarchy-audio-control.socket'

            kind = c['kind']
            if kind == 0:
                # Reject unsafe --stage paths containing.. /. / relative / root.
                res = run_cmd(
                    [script, 'install', '--stage', c['bad_stage'], '--binary', str(fake_bin)],
                    env=env,
                )
                assert res.returncode == 2, f'accepted bad stage {c["bad_stage"]}'
            elif kind == 1:
                # Pre-existing original unit + activation state recorded on install and
                # restored verbatim on uninstall!
                unit_dir.mkdir(parents=True, mode=0o755)
                orig_text = f'[Unit]\nDescription=Original\n{c["custom_note"]}\n'
                svc_unit.write_text(orig_text)
                state_file.write_text(json.dumps({
                    'omarchy-audio-control.service': {
                        'enable': c['orig_enable'],
                        'active': c['orig_active'],
                    },
                    'omarchy-audio-control.socket': {
                        'enable': 'disabled',
                        'active': 'inactive',
                    },
                }))
                r1 = run_cmd([script, 'install', '--stage', str(stage), '--binary', str(fake_bin)], env=env)
                assert r1.returncode == 0, f'install failed: {r1.stderr}'
                r2 = run_cmd([script, 'uninstall', '--stage', str(stage)], env=env)
                assert r2.returncode == 0, f'uninstall failed: {r2.stderr}'
                assert svc_unit.read_text() == orig_text, 'original service unit not restored'
                final_state = json.loads(state_file.read_text())['omarchy-audio-control.service']
                assert final_state['enable'] == c['orig_enable']
                assert final_state['active'] == c['orig_active']
                assert not (libexec / 'current').exists()
            elif kind == 2:
                # Post-install user customization preserved across upgrade AND uninstall!
                r1 = run_cmd([script, 'install', '--stage', str(stage), '--binary', str(fake_bin)], env=env)
                assert r1.returncode == 0, r1.stderr
                edited = svc_unit.read_text() + f'\n{c["custom_note"]}\n'
                svc_unit.write_text(edited)
                r2 = run_cmd([script, 'install', '--stage', str(stage), '--binary', str(fake_bin)], env=env)
                assert r2.returncode == 0, r2.stderr
                assert svc_unit.read_text() == edited, 'upgrade clobbered user unit edit'
                r3 = run_cmd([script, 'uninstall', '--stage', str(stage)], env=env)
                assert r3.returncode == 0, r3.stderr
                assert svc_unit.read_text() == edited, 'uninstall deleted user-edited service unit'
                assert not sock_unit.exists(), 'unmodified socket unit should be removed on uninstall'
            elif kind == 3:
                # Multiple installs prune stale releases keeping only current + previous (<= 2).
                for _ in range(c['extra_releases'] + 1):
                    r = run_cmd([script, 'install', '--stage', str(stage), '--binary', str(fake_bin)], env=env)
                    assert r.returncode == 0, r.stderr
                rels = [p for p in (libexec / 'releases').iterdir() if p.name.startswith('release.')]
                assert len(rels) == 2, f'expected 2 retained releases (current+prev), got {len(rels)}'
            else:
                # Symlinked libexec or unit dir rejected cleanly.
                victim = base / 'victim-dir'
                victim.mkdir(mode=0o755)
                (stage / '.local/libexec').mkdir(parents=True, mode=0o755)
                libexec.symlink_to(victim)
                r = run_cmd([script, 'install', '--stage', str(stage), '--binary', str(fake_bin)], env=env)
                assert r.returncode != 0, 'accepted symlinked libexec directory'

    def shrink(c):
        return shrink_dict_fields(c, {
            'bad_stage': lambda s: ['relative/stage'] if s != 'relative/stage' else [],
            'custom_note': lambda s: shrink_prefixed_str('# user custom ', s),
            'orig_enable': lambda s: ['disabled'] if s != 'disabled' else [],
            'orig_active': lambda s: ['inactive'] if s != 'inactive' else [],
            'extra_releases': lambda v: shrink_int_min(v, 2),
        })

    check_property(
        'prop_rust_backend_installer_preserves_edits_and_validates_paths',
        11,
        60,
        gen,
        pred,
        shrink=shrink,
    )


# ---------------------------------------------------------------------------
# 12. Packaging build-release.py & launch-backend.py security invariants
# ---------------------------------------------------------------------------


def prop_build_release_and_launch_backend_security_invariants():
    build_rel = load_py_module('prop_build_release', PACKAGING / 'build-release.py')
    launch_be = load_py_module('prop_launch_backend', PACKAGING / 'launch-backend.py')

    # Static repo packaging checks: manifest description <= 500 chars, no duplicate
    # packaging/manifest.json, and source_id(ROOT) matches backend-release.json.
    assert not (PACKAGING / 'manifest.json').exists(), 'stale duplicate packaging/manifest.json exists'
    for mpath in (ROOT / 'manifest.json', PACKAGING / 'manifest.template.json'):
        m = json.loads(mpath.read_text())
        assert len(m['description']) <= 500, f'{mpath} description exceeds 500 chars'
        assert len(m['barWidget']['description']) <= 500
    release_meta = json.loads((ROOT / 'backend-release.json').read_text())
    live_source_id = build_rel.source_id(ROOT)
    assert live_source_id == release_meta['buildId'], 'source_id(ROOT) drifted from backend-release.json'

    def fake_elf(machine_code: int, extra: bytes = b'') -> bytes:
        hdr = bytearray(20)
        hdr[0:6] = b'\x7fELF\x02\x01'
        struct.pack_into('<H', hdr, 18, machine_code)
        return bytes(hdr) + extra

    class FakeTools:
        def __init__(self, info):
            self._info = info

        def inspect(self, _binary):
            return self._info

    def gen(rng):
        bad_machine = rng.int(1, 500)
        if bad_machine in (62, 183):
            bad_machine = 40
        return {
            'kind': rng.int(0, 6),
            'target_pair': rng.pick(list(launch_be.TARGETS.values())),
            'bad_machine': bad_machine,
            'bad_mode': rng.pick([0o775, 0o777, 0o757, 0o735, 0o644]),
            'build_id': rng.hex(64),
            'payload': rng.alpha(4, 32).encode('utf-8'),
            'stale_count': rng.int(2, 8),
            'keep_count': rng.int(1, 3),
            'subdir': rng.pick(['qml/core', 'backend/src', 'scripts', 'packaging']),
            'sym_name': 'sym_' + rng.lower(3, 8),
        }

    def pred(c):
        target, machine = c['target_pair']
        tools = FakeTools({
            'buildId': c['build_id'],
            'target': target,
            'protocolVersion': 1,
        })
        with tempfile.TemporaryDirectory(prefix='audio-prop-pkg-') as td:
            base = Path(td)
            kind = c['kind']
            if kind == 0:
                # Valid ELF with matching machine, mode 0755, matching SHA-256 -> accepted.
                b = base / 'svc'
                raw = fake_elf(machine, c['payload'])
                b.write_bytes(raw)
                b.chmod(0o755)
                sha = hashlib.sha256(raw).hexdigest()
                assert launch_be.matches(b, target, machine, c['build_id'], tools, cached=True, expected_sha256=sha)
            elif kind == 1:
                # Foreign ELF architecture rejected BEFORE inspect() is called!
                b = base / 'svc-foreign'
                b.write_bytes(fake_elf(c['bad_machine'], c['payload']))
                b.chmod(0o755)

                class BoomTools:
                    def inspect(self, _):
                        raise AssertionError('inspect must not execute foreign-arch binary!')

                assert not launch_be.matches(b, target, machine, c['build_id'], BoomTools())
            elif kind == 2:
                # Group/world-writable or non-executable binary rejected.
                b = base / 'svc-mode'
                b.write_bytes(fake_elf(machine, c['payload']))
                b.chmod(c['bad_mode'])
                assert not launch_be.matches(b, target, machine, c['build_id'], tools)
            elif kind == 3:
                # Wrong SHA-256 rejected BEFORE inspect().
                b = base / 'svc-sha'
                b.write_bytes(fake_elf(machine, c['payload']))
                b.chmod(0o755)
                wrong_sha = hashlib.sha256(c['payload'] + b'!').hexdigest()
                assert not launch_be.matches(b, target, machine, c['build_id'], tools, expected_sha256=wrong_sha)
            elif kind == 4:
                # Symlink or hardlink (when cached=True) rejected.
                real = base / 'real'
                real.write_bytes(fake_elf(machine, c['payload']))
                real.chmod(0o755)
                sym = base / 'sym'
                sym.symlink_to(real)
                assert not launch_be.matches(sym, target, machine, c['build_id'], tools)
                hard = base / 'hard'
                os.link(real, hard)
                assert not launch_be.matches(hard, target, machine, c['build_id'], tools, cached=True)
            elif kind == 5:
                # prune_old_builds keeps keep_build_id + newest keep_count-1 valid 64-hex dirs,
                # and never deletes non-64-hex dirs or symlinks.
                cache = base / 'cache'
                cache.mkdir()
                keep_dir = cache / c['build_id']
                keep_dir.mkdir()
                non_hex = cache / 'target'
                non_hex.mkdir()
                outside = base / 'outside'
                outside.mkdir()
                sym_hex = cache / ('a' * 63 + '0')
                if sym_hex.name != c['build_id']:
                    sym_hex.symlink_to(outside)
                hex_dirs = []
                for i in range(c['stale_count']):
                    h = f'{i:064x}'
                    if h == c['build_id']:
                        continue
                    d = cache / h
                    d.mkdir()
                    os.utime(d, (1000 + i * 10, 1000 + i * 10))
                    hex_dirs.append(d)
                launch_be.prune_old_builds(cache, c['build_id'], keep_count=c['keep_count'])
                assert keep_dir.exists(), 'keep_build_id was pruned'
                assert non_hex.exists(), 'non-hex target dir was pruned'
                assert outside.exists(), 'symlink target was pruned'
                surviving = [d for d in hex_dirs if d.exists()]
                expected_keep = min(len(hex_dirs), max(0, c['keep_count'] - 1))
                assert len(surviving) == expected_keep, f'expected {expected_keep} surviving, got {len(surviving)}'
                for newest in hex_dirs[-expected_keep:] if expected_keep > 0 else []:
                    assert newest.exists(), 'newest build was pruned'
            else:
                # _check_no_symlinks catches symlinks injected anywhere in the release tree.
                tree = base / 'release'
                sub = tree / c['subdir']
                sub.mkdir(parents=True)
                target_file = base / 'outside.txt'
                target_file.write_text('x')
                (sub / c['sym_name']).symlink_to(target_file)
                raised = False
                try:
                    build_rel._check_no_symlinks(tree)
                except ValueError:
                    raised = True
                assert raised, '_check_no_symlinks failed to catch injected symlink'

    valid_machines = {m for _, m in launch_be.TARGETS.values()}

    def shrink_bad_machine(m):
        return [cand for cand in shrink_int_min(m, 1) if cand not in valid_machines]

    def shrink(c):
        return shrink_dict_fields(c, {
            'bad_machine': shrink_bad_machine,
            'bad_mode': lambda m: [0o644] if m != 0o644 else [],
            'build_id': shrink_hex_fixed,
            'payload': lambda b: [b'a'] if len(b) > 1 else [],
            'stale_count': lambda v: shrink_int_min(v, 2),
            'keep_count': lambda v: shrink_int_min(v, 1),
            'sym_name': lambda s: shrink_prefixed_str('sym_', s),
        })

    check_property(
        'prop_build_release_and_launch_backend_security_invariants',
        12,
        256,
        gen,
        pred,
        shrink=shrink,
    )


# ---------------------------------------------------------------------------
# 13. Rust MSRV 1.85 compatibility (no let-chains), jq 1.7 syntax & \A...\z
#     multiline anchor behavior, and shell syntax invariants
# ---------------------------------------------------------------------------


def prop_rust_msrv_185_no_let_chains_and_shell_syntax():
    rust_files = sorted(
        list((ROOT / 'backend/src').rglob('*.rs'))
        + list((ROOT / 'backend/tests').rglob('*.rs'))
    )
    script_files = sorted(p for p in SCRIPTS.iterdir() if p.is_file())
    assert rust_files and script_files

    def strip_rust_comments_and_strings(src: str) -> str:
        # Strip block comments, line comments, raw strings, and normal strings so
        # let-chain syntax inside comments or test fixture strings never causes false positives.
        pattern = re.compile(
            r'/\*[\s\S]*?\*/'
            r'|//[^\n]*'
            r'|r(#*)"[\s\S]*?"\1'
            r'|"(?:\\.|[^"\\])*"'
        )
        return pattern.sub('""', src)

    let_chain_re = re.compile(
        r'(?:&&|\|\|)\s*let\s+[^=;{}]+=\s*'
        r'|\b(?:if|while)\s+let\s+[^\n{;]+&&'
    )

    # 1. Exhaustive once-per-run check across ALL backend/src/**/*.rs AND backend/tests/**/*.rs.
    for rf in rust_files:
        clean = strip_rust_comments_and_strings(rf.read_text(encoding='utf-8'))
        match = let_chain_re.search(clean)
        assert match is None, (
            f'{rf.relative_to(ROOT)} uses Rust 1.88+ let-chain: {match.group(0)!r}'
        )

    # 2. Exhaustive once-per-run bash -n check & jq \A...\z anchor audit across ALL scripts.
    for sf in script_files:
        res = run_cmd(['bash', '-n', str(sf)])
        assert res.returncode == 0, f'bash -n failed on {sf}: {res.stderr}'
        text = sf.read_text(encoding='utf-8')
        if sf.name in ('audio-app-rules', 'audio-preferences'):
            assert 'test("^[0-9a-f]{12}$")' not in text, f'{sf.name} uses multiline ^$ for MAC regex'
            assert 'test("^[0-9a-f]{16}$")' not in text, f'{sf.name} uses multiline ^$ for group ID regex'
            assert ('\\A[0-9a-f]{' in text or '\\A([0-9a-f]{12}|' in text) and '\\z' in text, (
                f'{sf.name} must anchor hex IDs with \\A...\\z'
            )

    # 3. Exhaustive jq 1.7 parenthesized `(reduce...) as $adjacency` check.
    jq_reduce_check = run_cmd([
        'jq', '-n',
        '([{from:1,to:2}] as $links | (reduce $links[] as $l ({};.[$l.from | tostring] = $l.to)) as $adj | $adj["1"])',
    ])
    assert jq_reduce_check.returncode == 0 and jq_reduce_check.stdout.strip() == '2'

    # 4. 256 genuinely randomized cases validating:
    #    (a) Rust MSRV 1.85 let-chain detector on randomized positive & negative Rust snippets, and
    #    (b) live `jq` execution proving \A...\z rejects trailing-newline and multiline hex
    #        injections (whereas ^...$ erroneously accepts trailing-newline strings in Oniguruma).
    def gen(rng):
        hex_len = rng.pick([12, 16])
        return {
            'kind': rng.int(0, 4),  # 0..2 = positive let-chains, 3..4 = valid MSRV 1.85 Rust
            'var': rng.lower(2, 8),
            'cond': rng.lower(2, 8),
            'expr': rng.lower(2, 8),
            'hex_len': hex_len,
            'hex_val': rng.hex(hex_len),
            'injected': rng.alpha(2, 12),
            'inject_before': rng.bool(),
            'jq_shape': rng.int(0, 2),  # 0=clean, 1=trailing_newline, 2=multiline_extra
        }

    def shrink(c):
        return shrink_dict_fields(c, {
            'var': lambda s: shrink_prefixed_str('', s, '', min_len=1),
            'cond': lambda s: shrink_prefixed_str('', s, '', min_len=1),
            'expr': lambda s: shrink_prefixed_str('', s, '', min_len=1),
            'hex_val': shrink_hex_fixed,
            'injected': lambda s: shrink_prefixed_str('', s, '', min_len=1),
            'inject_before': lambda b: [False] if b else [],
            'jq_shape': lambda v: shrink_int_min(v, 0),
        })

    def pred(c):
        kind = c['kind']
        var = c['var']
        cond = c['cond']
        expr = c['expr']
        if kind == 0:
            snippet = f'fn f() {{ if {cond} && let Some({var}) = {expr}() {{ }} }}'
            expect_chain = True
        elif kind == 1:
            snippet = f'fn f() {{ if let Some({var}) = {expr}() && {cond} {{ }} }}'
            expect_chain = True
        elif kind == 2:
            snippet = f'fn f() {{ while let Some({var}) = {expr}() && {cond} {{ }} }}'
            expect_chain = True
        elif kind == 3:
            snippet = f'fn f() {{ if {cond} {{ if let Some({var}) = {expr}() {{ }} }} }}'
            expect_chain = False
        else:
            snippet = (
                f'// if {cond} && let Some({var}) = {expr}()\n'
                f'fn f() {{ let _s = "if let Some({var}) = {expr}() && {cond}"; if {cond} && true {{ }} }}'
            )
            expect_chain = False

        detected = let_chain_re.search(strip_rust_comments_and_strings(snippet)) is not None
        assert detected == expect_chain, f'let-chain detector mismatch for {snippet!r}'

        # Live jq verification of \A...\z vs ^...$ on randomized hex / multiline inputs.
        n = c['hex_len']
        shape = c['jq_shape']
        if shape == 0:
            candidate = c['hex_val']
        elif shape == 1:
            candidate = f'{c["hex_val"]}\n'
        else:
            candidate = (
                f'{c["injected"]}\n{c["hex_val"]}'
                if c['inject_before']
                else f'{c["hex_val"]}\n{c["injected"]}'
            )
        jq_res = run_cmd([
            'jq', '-cn',
            '--arg', 's', candidate,
            f'[($s | test("\\\\A[0-9a-f]{{{n}}}\\\\z")), ($s | test("^[0-9a-f]{{{n}}}$"))]',
        ])
        assert jq_res.returncode == 0, f'jq failed: {jq_res.stderr}'
        full_match, caret_dollar_match = json.loads(jq_res.stdout)
        assert full_match == (shape == 0), (
            f'\\A...\\z mismatch on {candidate!r}: got {full_match}'
        )
        if shape == 1:
            assert caret_dollar_match is True, (
                f'expected ^...$ to accept trailing newline {candidate!r} while \\A...\\z rejects it'
            )

    check_property(
        'prop_rust_msrv_185_no_let_chains_and_shell_syntax', 13, 256, gen, pred, shrink=shrink
    )


def prop_store_lock_and_launch_fail_closed_regressions():
    common = str(SCRIPTS / '.audio-common')
    prefs_script = str(SCRIPTS / 'audio-preferences')
    rules_script = str(SCRIPTS / 'audio-app-rules')
    launch_be = load_py_module('prop_launch_backend_fail_closed', PACKAGING / 'launch-backend.py')

    def gen(rng):
        return {
            'bad_prefix': rng.pick(['hw:', 'bt-', 'mac_', 'bad:']),
            'corrupt_manifest': rng.bool(),
        }

    def pred(c):
        with tempfile.TemporaryDirectory(prefix='audio-prop-inv-') as td:
            base = Path(td)
            # user-owned 0o1777 sticky world-writable directory rejected consistently with Rust.
            sticky = base / 'sticky'
            sticky.mkdir(mode=0o700)
            sticky.chmod(0o1777)
            res = run_cmd(
                ['bash', '-c', f'source "{common}" && audio_open_lock_path "{sticky / "test.lock"}" 9'],
            )
            assert res.returncode != 0, 'audio_open_lock_path accepted user-owned 0o1777 sticky dir'

            # audio-preferences rejects prefixed MAC & keeps newest duplicate MAC at tail.
            pref_file = base / 'audio-preferences.json'
            bt = {'AA:BB:CC:DD:EE:FF': 'old', f'{c["bad_prefix"]}00:11:22:33:44:55': 'bad'}
            for i in range(1, 129):
                bt[f'00:11:22:33:{i // 256:02x}:{i % 256:02x}'] = f'p-{i}'
            bt['aa-bb-cc-dd-ee-ff'] = 'newest'
            pref_file.write_text(json.dumps({'version': 1, 'bluetoothProfiles': bt}))
            res = run_cmd([prefs_script, 'show'], env={'OMARCHY_AUDIO_PREFERENCES_FILE': str(pref_file)})
            assert res.returncode == 0, res.stderr
            shown_bt = json.loads(res.stdout)['bluetoothProfiles']
            assert len(shown_bt) == 128
            assert shown_bt.get('aabbccddeeff') == 'newest'
            assert '001122334455' not in shown_bt

            # audio-app-rules keeps newest duplicate rule at tail.
            rules_file = base / 'audio-rules.json'
            raw_rules = [{'app': 'Firefox', 'direction': 'playback', 'target': 'old'}]
            for i in range(1, 65):
                raw_rules.append({'app': f'app-{i}', 'direction': 'playback', 'target': 'speakers'})
            raw_rules.append({'app': 'firefox', 'direction': 'playback', 'target': 'headphones'})
            rules_file.write_text(json.dumps({'version': 1, 'appRules': raw_rules}))
            res = run_cmd([rules_script, 'show'], env={'OMARCHY_AUDIO_RULES_FILE': str(rules_file)})
            assert res.returncode == 0, res.stderr
            shown_rules = json.loads(res.stdout)['appRules']
            assert len(shown_rules) == 64
            assert shown_rules[-1] == {'app': 'firefox', 'direction': 'playback', 'target': 'headphones'}

            # launch-backend.py fails closed on missing/corrupt backend-release.json.
            plugin = base / 'plugin'
            (plugin / 'bin').mkdir(parents=True)
            bundled = plugin / 'bin/omarchy-audio-service'
            hdr = bytearray(20)
            hdr[0:6] = b'\x7fELF\x02\x01'
            struct.pack_into('<H', hdr, 18, 62)
            bundled.write_bytes(bytes(hdr) + b'fake')
            bundled.chmod(0o755)
            if c['corrupt_manifest']:
                (plugin / 'backend-release.json').write_text('{corrupt')
            assert launch_be.bundled_sha256(plugin, 'x86_64-unknown-linux-gnu', 'b' * 64) is None

    check_property('prop_store_lock_and_launch_fail_closed_regressions', 14, 16, gen, pred)


def main():
    prop_shrinker_minimizes_counterexamples()
    prop_audio_common_rejects_unsafe_runtime_and_locks()
    prop_symlinked_lock_directory_safety()
    prop_bounded_capture_producer_status_size_and_nul()
    prop_audio_preferences_lru_eviction_and_mac_validation()
    prop_audio_app_rules_jq_parity_and_safety()
    prop_audio_menu_entry_jsonc_roundtrip_and_preservation()
    prop_speaker_test_channel_clamp_and_sink_uniqueness()
    prop_strict_helper_cli_and_recovery_exit_codes()
    prop_place_advanced_window_special_workspace_ids()
    prop_rust_backend_installer_preserves_edits_and_validates_paths()
    prop_build_release_and_launch_backend_security_invariants()
    prop_rust_msrv_185_no_let_chains_and_shell_syntax()
    prop_store_lock_and_launch_fail_closed_regressions()
    print(f'PASS: {passed_properties} shell/packaging bug-history properties ({total_cases} generated cases, base seed={BASE_SEED})')


if __name__ == '__main__':
    main()
