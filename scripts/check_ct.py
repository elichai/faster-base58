"""Build a linked Linux x86-64 or Wasm CT consumer and inventory its machine code."""
import argparse
import os
from pathlib import Path
import platform
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
EXPORTS = {'encode32', 'encode64', 'decode32', 'decode64', 'padded'}
# A review trigger for this fixed-width consumer, not a CPU latency model.
REVIEW = re.compile(r'^(?:i?div|v?(?:div|sqrt|p?gather)|pdep|pext|__u?div)', re.I)


def run(*args, **kwargs):
    subprocess.run(args, cwd=ROOT, check=True, **kwargs)


def inspect(path, sse41):
    asm = subprocess.check_output(
        ['objdump', '-Cd', '-Mintel', '--no-show-raw-insn', path], text=True)
    path.with_suffix('.asm').write_text(asm)
    bodies = {}
    current = None
    for line in asm.splitlines():
        label = re.fullmatch(r'[0-9a-f]+ <(.+)>:', line)
        if label:
            current = label[1]
            bodies[current] = []
        elif current and re.match(r'\s*[0-9a-f]+:\s+\w', line):
            bodies[current].append(line)
    missing = EXPORTS - bodies.keys()
    if missing:
        raise SystemExit(f'missing consumer symbols: {sorted(missing)}')
    findings = []
    # Include outlined crate functions. Report indirect calls for manual
    # follow-up; a symbol inventory cannot recover the entire call graph.
    for name, lines in bodies.items():
        if name not in EXPORTS and 'faster_base58::' not in name:
            continue
        branches = indexed = 0
        for line in lines:
            op = line.split()[1]
            if REVIEW.match(op) or re.search(r'<__u?(?:div|mod)\w*', line):
                findings.append((name, line))
            branches += op.startswith('j') and op != 'jmp'
            indexed += '[' in line and '*' in line and op not in ('lea', 'nop')
            if op in ('call', 'jmp') and not re.search(r'\s[0-9a-f]+ <', line):
                print('indirect', name, line)
        print(name, 'conditional jumps', branches, 'scaled operands', indexed)
    # A missing vector parser can silently leave only the fallback under test.
    for tier, shuffle in [('sse41', 'pshufb'), ('avx2', 'vpshufb')]:
        if sse41 and tier == 'avx2':
            continue
        if not any(line.split()[1] == shuffle for name, lines in bodies.items()
                   if f'parse_{tier}' in name or name.startswith('decode')
                   for line in lines):
            raise SystemExit(f'{tier} decoder shuffle absent, inspect the linked code')
    if findings:
        raise SystemExit(f'review operands before accepting these instructions: {findings}')


def inspect_wasm(out):
    """Check the fixed-width consumer after LTO, before engine lowering."""
    triple = 'wasm32-unknown-unknown'
    for mode, flags in [('portable', []), ('simd128', ['-Ctarget-feature=+simd128'])]:
        target = out.resolve() / mode
        env = os.environ.copy()
        env.pop('CARGO_ENCODED_RUSTFLAGS', None)
        env['RUSTFLAGS'] = ' '.join(flags)
        env['CARGO_TARGET_DIR'] = str(target)
        run('cargo', 'build', '--target', triple, '--locked', '--release', '--lib',
            '--no-default-features', '--features', 'constant-time', env=env)
        lib = target / triple / 'release'
        run('rustc', '--target', triple, '--edition=2024', '--crate-type=cdylib',
            '-Copt-level=3', '-Clto=fat', '-Ccodegen-units=1', '-Cpanic=abort',
            *flags, '-L', f'dependency={lib}/deps', '--extern',
            f'faster_base58={lib}/libfaster_base58.rlib', '--emit=asm,link',
            '--out-dir', target, 'tools/ct/wasm.rs')
        path = target / 'wasm.s'
        asm = path.read_text()
        for name in EXPORTS:
            if not re.search(rf'^{name}:', asm, re.M):
                raise SystemExit(f'{path}: missing {name}')
        if re.search(r'^\s*i(?:32|64)\.(?:div|rem)_[us]\b', asm, re.M):
            raise SystemExit(f'{path}: review integer division in fixed-width consumer')
        if mode == 'simd128' and 'i8x16.swizzle' not in asm:
            raise SystemExit(f'{path}: missing register swizzles')
        print(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--memcheck', action='store_true')
    mode.add_argument('--wasm', action='store_true')
    parser.add_argument('--out', type=Path, default=ROOT / 'target/ct-review')
    args = parser.parse_args()
    if args.wasm:
        inspect_wasm(args.out)
        return
    if (platform.system(), platform.machine()) != ('Linux', 'x86_64'):
        raise SystemExit('this check requires x86-64 Linux and GNU objdump')
    run('rustc', '-vV')
    for mode in ('auto', 'sse41'):
        target = args.out.resolve() / mode
        env = os.environ.copy()
        env['CARGO_TARGET_DIR'] = str(target)
        env['RUSTFLAGS'] = '--cfg fuzzing' if mode == 'sse41' else ''
        env.pop('CARGO_ENCODED_RUSTFLAGS', None)
        env['FASTER_BASE58_FUZZ_MAX_ISA'] = 'sse41'
        run('cargo', 'build', '--locked', '--release', '--lib', '--no-default-features',
            '--features', 'constant-time', env=env)
        lib = target / 'release'
        output = target / 'libct_consumer.so'
        run('rustc', '--edition=2024', '--crate-type=cdylib', '-Copt-level=3',
            '-Clto=fat', '-Ccodegen-units=16', '-L', f'dependency={lib}/deps',
            '--extern', f'faster_base58={lib}/libfaster_base58.rlib',
            'tools/ct/consumer.rs', '-o', output)
        print(mode, output)
        inspect(output, mode == 'sse41')
        if args.memcheck:
            driver = target / 'taint'
            run('cc', '-O2', 'tools/ct/taint.c', '-L', target, '-lct_consumer',
                '-Wl,-rpath,$ORIGIN', '-o', driver)
            run('valgrind', '--tool=memcheck', '--error-exitcode=1',
                '--track-origins=yes', driver)


if __name__ == '__main__':
    main()
