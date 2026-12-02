#!/usr/bin/env python3
"""Check the normal API and the feature-gated internals namespace downstream."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
NAMES = [f'{direction}_{backend}' for direction in ['encode', 'decode']
         for backend in ['batched', 'karatsuba', 'matrix', 'matrix_portable',
                         'ntt', 'ntt_cached', 'ntt_portable']]
NAMES += ['encode_radix', 'encode_radix_portable', 'decode', 'encode_into', 'decode_into',
          'encode_string', 'decode_vec', 'decode_array', 'max_encoded_len',
          'Encoder', 'Decoder']
HOOKS = ['Multiplier', 'Leaves', 'decode_with', 'encode_tuned', 'ifma_threshold',
         'mul_with', 'scratch_len', 'fold_wrapped', 'ntt_mul', 'ntt_mul_wrapped',
         'encode_karatsuba_with', 'encode_matrix_with',
         'encode_matrix_whole', 'encode_matrix_cache_memory', 'fixed_matrix_table_bytes',
         'decode_matrix_cache_memory', 'decode_matrix_forced', 'decode_ntt_with',
         'encode_ntt_with', 'decode_ntt_same_leaves', 'encode_ntt_same_leaves',
         'ntt_cache_memory', 'MATRIX_ENCODE_MIN_BYTES', 'MATRIX_ENCODE_MAX_BYTES',
         'MATRIX_DECODE_MIN_CHARS', 'MATRIX_DECODE_MAX_CHARS', 'dc_decode_min_digits']
PROFILES = [('default', [], True), ('cache', ['cache'], True),
            ('internals', ['__internals'], True), ('cache-internals', ['cache', '__internals'], True),
            ('no-alloc', [], False), ('no-alloc-check', ['check'], False), ('check', ['check'], True)]

NORMAL = r'''
use faster_base58::{Base58, BufferTooSmall, Error};
fn main() {
    const BASE58: Base58 = Base58::bitcoin();
    let mut text = [0xA5; 16];
    let mut bytes = [0xA5; 16];
    assert_eq!(BASE58.encode([0, 0, 1]).onto(&mut text), Ok("112"));
    assert!(text[3..].iter().all(|&b| b == 0xA5));
    assert_eq!(BASE58.decode("112").onto(&mut bytes).unwrap(), [0, 0, 1]);
    assert!(bytes[3..].iter().all(|&b| b == 0xA5));
    assert_eq!(BASE58.decode("112").into_array::<3>(), Ok([0, 0, 1]));
    assert_eq!(BASE58.decode("112").into_array::<4>(), Err(Error::InvalidLength { expected: 4, actual: 3 }));
    assert_eq!(BASE58.decode("112").into_array::<2>(), Err(Error::BufferTooSmall));
    assert_eq!(BASE58.max_encoded_len(usize::MAX), usize::MAX);
    assert_eq!(BASE58.encode([0]).onto(&mut []), Err(BufferTooSmall));
    assert_eq!(BASE58.decode("1é").onto(&mut bytes), Err(Error::InvalidCharacter { index: 1 }));
    assert_eq!(match Error::BufferTooSmall {
        Error::BufferTooSmall => "capacity",
        _ => "other",
    }, "capacity");
}
'''

OWNED = r'''
use faster_base58::Base58;
fn main() {
    assert_eq!(Base58::bitcoin().encode([0, 0, 1]).into_string(), "112");
    assert_eq!(Base58::bitcoin().encode([0, 0, 1]).into_vec(), b"112");
    assert_eq!(Base58::bitcoin().decode("112").into_vec().unwrap(), [0, 0, 1]);
}
'''

CHECK = r'''
use faster_base58::Base58;
fn main() {
    const BASE58: Base58 = Base58::bitcoin().with_check_version(0);
    let mut output = [0; 32];
    let text = BASE58.encode([42; 16]).onto(&mut output).unwrap();
    let mut expected = [42; 17]; expected[0] = 0;
    assert_eq!(BASE58.decode(text).into_array::<17>().unwrap(), expected);
    assert_eq!(Base58::bitcoin().with_check().decode("3QJmnh").into_array::<0>(), Ok([]));
    assert_eq!(Base58::bitcoin().with_check().max_encoded_len(usize::MAX), usize::MAX);
}
'''

INTERNAL = r'''
#![allow(unused_imports)]
use faster_base58::{BufferTooSmall, Error};
use faster_base58::internals::*;
use faster_base58::internals::{HOOK_NAMES};
#[cfg(target_arch = "x86_64")]
use faster_base58::internals::{ifma_mul, ifma_scratch_len};
fn main() {
    type Encode = fn(&[u8], &mut [u8]) -> Result<usize, BufferTooSmall>;
    type Decode = fn(&[u8], &mut [u8]) -> Result<usize, Error>;
    let encoders: [Encode; 9] = [encode_batched, encode_karatsuba, encode_matrix, encode_matrix_portable,
                               encode_ntt, encode_ntt_cached, encode_ntt_portable,
                               encode_radix, encode_radix_portable];
    let decoders: [Decode; 7] = [decode_batched, decode_karatsuba, decode_matrix, decode_matrix_portable,
                               decode_ntt, decode_ntt_cached, decode_ntt_portable];
    let _: Option<&dyn Multiplier> = None;
    let _ = (Leaves::Horner, Leaves::Matrix);
    for encode in encoders {
        let mut output = [0xA5; 8];
        assert_eq!(encode(&[0, 0, 1], &mut output), Ok(3));
        assert_eq!(&output[..3], b"112");
        assert_eq!(&output[3..], &[0xA5; 5]);
    }
    for decode in decoders {
        let mut output = [0xA5; 8];
        assert_eq!(decode(b"112", &mut output), Ok(3));
        assert_eq!(&output[..3], &[0, 0, 1]);
        assert_eq!(&output[3..], &[0xA5; 5]);
    }
}
'''.replace('HOOK_NAMES', ', '.join(HOOKS))


def fingerprint(source):
    paths = [source / 'Cargo.toml', source / 'Cargo.lock']
    paths += list((source / 'src').rglob('*.rs')) + list((source / 'tests/support').rglob('*.rs'))
    digest = hashlib.sha256()
    for path in sorted(paths):
        digest.update(str(path.relative_to(source)).encode() + b'\0' + path.read_bytes())
    return digest.hexdigest()


def run(command, label, source, output, environment):
    prefix = ['rtk', 'proxy'] if shutil.which('rtk') else []
    result = subprocess.run([*prefix, *map(str, command)], cwd=source, env=environment,
                            capture_output=True, encoding='utf-8')
    (output / (label + '.stdout')).write_text(result.stdout, encoding='utf-8')
    (output / (label + '.stderr')).write_text(result.stderr, encoding='utf-8')
    return result


def build_environment():
    environment = dict(os.environ, RUSTFLAGS='', CARGO_INCREMENTAL='0')
    for key in ['CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_RUSTFLAGS',
                'CARGO_BUILD_TARGET', 'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR']:
        environment.pop(key, None)
    return environment


def self_test(source, output):
    from unittest.mock import patch

    optimized_output = output / 'optimized'
    optimized = subprocess.run([sys.executable, '-O', __file__,
        '--source', str(output / 'missing-source'), '--output', str(optimized_output)],
        capture_output=True, text=True)
    assert optimized.returncode != 0 and 'do not use Python -O' in optimized.stderr
    assert not optimized_output.exists()

    stdout = '{"reason":"compiler-artifact"}\n'
    stderr = '{"level":"error","code":{"code":"E0432"},"message":"unresolved import"}\n'
    command = ['rustc', '--error-format=json']
    for available in [False, True]:
        completed = subprocess.CompletedProcess(command, 1, stdout, stderr)
        with patch.object(shutil, 'which', return_value='/test/rtk' if available else None):
            with patch.object(subprocess, 'run', return_value=completed) as child:
                actual = run(command, 'rtk' if available else 'direct', source, output, {})
        expected = ['rtk', 'proxy', *command] if available else command
        assert child.call_args.args == (expected,)
        assert 'shell' not in child.call_args.kwargs
        assert actual.stdout == stdout and actual.stderr == stderr
        assert json.loads(actual.stderr)['code']['code'] == 'E0432'
    poison = {name: 'poison' for name in ['CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_RUSTFLAGS',
              'CARGO_BUILD_TARGET', 'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR']}
    with patch.dict(os.environ, {**poison, 'RUSTUP_TOOLCHAIN': 'retained-toolchain'}, clear=True):
        environment = build_environment()
    assert not set(poison) & set(environment)
    assert environment['RUSTUP_TOOLCHAIN'] == 'retained-toolchain'
    (output / 'self-test.json').write_text(json.dumps(dict(status='pass',
        checks=['direct subprocess without RTK', 'optional RTK prefix', 'JSON diagnostics unchanged',
                'host target/output environment isolated', 'user toolchain retained', 'optimized Python rejected']), indent=2) + '\n')
    print('PASS public-API checker self-test; no compiler or worker ran')


def check_fixture(name, source_file, profile, rlib, source, output, environment, expected=None):
    destination = output / profile / name
    label = profile + '-' + name
    built = run(['rustc', '--edition=2024', '--error-format=json', '--crate-name', name,
                 source_file, '--extern', 'faster_base58=' + str(rlib),
                 '-L', 'dependency=' + str(rlib.parent / 'deps'), '-o', destination],
                label, source, output, environment)
    if expected:
        code, subject = expected
        diagnostics = [json.loads(line) for line in built.stderr.splitlines() if line.startswith('{')]
        assert built.returncode == 1 and any(row.get('level') == 'error'
            and (row.get('code') or {}).get('code') == code and subject in row.get('message', '')
            for row in diagnostics), (label, built.stderr)
    else:
        assert built.returncode == 0, (label, built.stderr)
        result = run([destination], label + '-run', source, output, environment)
        assert result.returncode == 0, (label, result.stderr)
    return dict(fixture=name, expected_error=expected, returncode=built.returncode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', type=Path, default=ROOT)
    parser.add_argument('--output', type=Path, required=True, help='new scratch directory')
    parser.add_argument('--self-test', action='store_true', help='check process/JSON/environment handling without compiling')
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('do not use Python -O: checks use assertions')
    source, output = args.source.resolve(), args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    if args.self_test:
        self_test(source, output)
        return
    before = fingerprint(source)
    fixtures = {'normal': NORMAL, 'internals_positive': INTERNAL,
                'root_bench': 'use faster_base58::bench; fn main() { let _ = bench::ifma_threshold; }\n',
                'private_encode': 'use faster_base58::encode::encode_batched; fn main() { let _ = encode_batched; }\n',
                'absent_internals': 'use faster_base58::internals; fn main() { let _ = internals::ifma_threshold; }\n',
                'private_no_alloc': 'use faster_base58::no_alloc; fn main() {}\n',
                'owned': OWNED, 'check': CHECK,
                'exhaustive_error': '''use faster_base58::Error;
fn main() { match Error::BufferTooSmall {
    Error::InvalidCharacter { .. } | Error::BufferTooSmall | Error::InvalidLength { .. } => (),
} }
'''}
    fixtures.update({'root_' + name: f'use faster_base58::{name}; fn main() {{ let _ = {name}; }}\n' for name in NAMES})
    for name, content in fixtures.items():
        (output / (name + '.rs')).write_text(content, encoding='utf-8')
    environment = build_environment()
    profiles = []
    for profile, features, defaults in PROFILES:
        (output / profile).mkdir()
        target = output / profile / 'target'
        command = ['cargo', 'build', '--locked', '--lib', '--manifest-path', source / 'Cargo.toml',
                   '--target-dir', target, '--message-format=json']
        if not defaults:
            command += ['--no-default-features']
        if features:
            command += ['--features', ','.join(features)]
        build = run(command, profile + '-build', source, output, environment)
        assert build.returncode == 0, (profile, build.stderr)
        messages = [json.loads(line) for line in build.stdout.splitlines() if line.startswith('{')]
        artifacts = [row for row in messages if row.get('reason') == 'compiler-artifact' and row['target']['name'] == 'faster_base58']
        expected_features = set(features) | ({'default', 'alloc'} if defaults else set())
        if '__internals' in features:
            expected_features.add('alloc')
        if 'cache' in features:
            expected_features.update(['alloc', 'std'])
        assert len(artifacts) == 1 and set(artifacts[0]['features']) == expected_features
        assert artifacts[0]['profile']['test'] is False
        rlib = target / 'debug/libfaster_base58.rlib'
        checks = [check_fixture('normal', output / 'normal.rs', profile, rlib, source, output, environment)]
        if 'check' not in features:
            checks.append(check_fixture('exhaustive_error', output / 'exhaustive_error.rs', profile,
                                        rlib, source, output, environment, ('E0004', 'non-exhaustive')))
        for name in NAMES:
            checks.append(check_fixture('root_' + name, output / ('root_' + name + '.rs'), profile,
                                        rlib, source, output, environment, ('E0432', name)))
        checks.append(check_fixture('root_bench', output / 'root_bench.rs', profile, rlib, source, output, environment, ('E0432', 'bench')))
        checks.append(check_fixture('private_encode', output / 'private_encode.rs', profile, rlib, source, output, environment, ('E0603', 'encode')))
        private_code = 'E0603' if not defaults or '__internals' in features else 'E0432'
        checks.append(check_fixture('private_no_alloc', output / 'private_no_alloc.rs', profile, rlib, source, output, environment, (private_code, 'no_alloc')))
        checks.append(check_fixture('owned', output / 'owned.rs', profile, rlib, source, output, environment,
                                    None if 'alloc' in expected_features else ('E0599', 'into_string')))
        checks.append(check_fixture('check', output / 'check.rs', profile, rlib, source, output, environment,
                                    None if 'check' in expected_features else ('E0599', 'with_check')))
        if '__internals' in features:
            checks.append(check_fixture('internals_positive', output / 'internals_positive.rs', profile, rlib, source, output, environment))
        else:
            checks.append(check_fixture('absent_internals', output / 'absent_internals.rs', profile, rlib, source, output, environment, ('E0432', 'internals')))
        profiles.append(dict(profile=profile, features=features,
                             resolved_features=artifacts[0]['features'], checks=checks,
                             rlib_sha256=hashlib.sha256(rlib.read_bytes()).hexdigest()))
        print('PASS', profile, len(checks), 'downstream checks', flush=True)
    assert fingerprint(source) == before, 'library/support sources changed during validation'
    receipt = dict(status='pass', created_utc=datetime.now(timezone.utc).isoformat(), source_sha256=before,
                   checker_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                   profiles=profiles)
    (output / 'receipt.json').write_text(json.dumps(receipt, indent=2) + '\n')
    print('PASS:', len(profiles), 'feature builds; API presence and rejection checks passed')


if __name__ == '__main__':
    main()
