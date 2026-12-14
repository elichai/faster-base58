"""Build a linked x86-64 Linux CT consumer and inventory its machine code."""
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


def inspect(path, scalar):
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
    if not scalar and not any('vpshufb' in line for name, lines in bodies.items()
                              if 'parse_avx2' in name or name.startswith('decode')
                              for line in lines):
        raise SystemExit('AVX2 decoder shuffle absent, inspect the linked code')
    if findings:
        raise SystemExit(f'review operands before accepting these instructions: {findings}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--memcheck', action='store_true')
    parser.add_argument('--out', type=Path, default=ROOT / 'target/ct-review')
    args = parser.parse_args()
    if (platform.system(), platform.machine()) != ('Linux', 'x86_64'):
        raise SystemExit('this check requires x86-64 Linux and GNU objdump')
    run('rustc', '-vV')
    for mode in ('auto', 'scalar'):
        target = args.out.resolve() / mode
        env = os.environ.copy()
        env['CARGO_TARGET_DIR'] = str(target)
        env['RUSTFLAGS'] = '--cfg fuzzing' if mode == 'scalar' else ''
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
        inspect(output, mode == 'scalar')
        if args.memcheck:
            driver = target / 'taint'
            run('cc', '-O2', 'tools/ct/taint.c', '-L', target, '-lct_consumer',
                '-Wl,-rpath,$ORIGIN', '-o', driver)
            run('valgrind', '--tool=memcheck', '--error-exitcode=1',
                '--track-origins=yes', driver)


if __name__ == '__main__':
    main()
