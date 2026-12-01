#!/usr/bin/env python3
"""Verify exact executed test counts from a cargo-nextest JUnit XML report."""
import argparse
from pathlib import Path
import tempfile
import xml.etree.ElementTree as ET


def verify_junit(path, expected):
    root = ET.parse(path).getroot()
    if root.tag != 'testsuites':
        raise ValueError(f'unexpected JUnit root tag: {root.tag}')
    tests = int(root.attrib['tests'])
    failures = int(root.attrib['failures'])
    errors = int(root.attrib['errors'])
    skipped = int(root.attrib['skipped'])
    cases = root.findall('.//testcase')
    bad_cases = [
        case.attrib.get('name', '?')
        for case in cases
        if case.find('failure') is not None
        or case.find('error') is not None
        or case.find('skipped') is not None
    ]
    if (tests, failures, errors, skipped) != (expected, 0, 0, 0) or len(cases) != expected or bad_cases:
        raise ValueError(
            f'JUnit mismatch in {path}: expected {expected} passing tests, got '
            f'tests={tests} failures={failures} errors={errors} skipped={skipped} '
            f'cases={len(cases)} bad={bad_cases}'
        )
    return len(cases)


def self_test():
    with tempfile.TemporaryDirectory() as tmp:
        report = Path(tmp) / 'junit.xml'
        report.write_text(
            '<testsuites name="nextest-run" tests="2" skipped="0" failures="0" errors="0">'
            '<testsuite name="s" tests="2" skipped="0" failures="0" errors="0">'
            '<testcase name="a"/><testcase name="b"/>'
            '</testsuite></testsuites>\n'
        )
        assert verify_junit(report, 2) == 2
        for expected in (1, 3):
            try:
                verify_junit(report, expected)
            except ValueError:
                pass
            else:
                raise AssertionError(f'accepted wrong count {expected}')
        bad = Path(tmp) / 'bad.xml'
        bad.write_text(
            '<testsuites name="nextest-run" tests="1" skipped="0" failures="1" errors="0">'
            '<testsuite name="s" tests="1" skipped="0" failures="1" errors="0">'
            '<testcase name="a"><failure/></testcase>'
            '</testsuite></testsuites>\n'
        )
        try:
            verify_junit(bad, 1)
        except ValueError:
            pass
        else:
            raise AssertionError('accepted failing testcase')
    print('check_junit self-test: pass')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('report', nargs='?', type=Path)
    parser.add_argument('--expected', type=int)
    parser.add_argument('--consume', action='store_true',
                        help='remove the report after parsing so a later step cannot reuse it')
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    if args.report is None or args.expected is None:
        parser.error('report and --expected are required unless --self-test is passed')
    try:
        count = verify_junit(args.report, args.expected)
    finally:
        if args.consume and args.report.exists():
            args.report.unlink()
    print(f'JUnit ok: {count} passed')


if __name__ == '__main__':
    main()
