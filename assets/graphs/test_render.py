"""Standard-library checks for the retained documentation and external inputs."""
import csv
import tempfile
import subprocess
import sys
import unittest
from pathlib import Path

from current import SERIES, TABLE_SIZES, check, size_deltas, tables, timing_cells


class DocumentationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        (self.root / 'assets/graphs').mkdir(parents=True)
        (self.root / 'docs').mkdir()
        for name in ['README.md', 'DESIGN.md', 'CORRECTNESS.md', 'REFERENCES.md', 'CI.md',
                     'docs/README.md', 'docs/performance.md']:
            (self.root / name).write_text('')
        names = ['m5-public', 'gcp-public', 'wasm-public']
        for name in names:
            (self.root / f'assets/graphs/{name}.svg').write_text(
                '<svg xmlns="http://www.w3.org/2000/svg"><title>Example</title></svg>')
        (self.root / 'README.md').write_text('\n'.join(f'![figure](assets/graphs/{name}.svg)' for name in names))

    def test_checks_retained_documents_without_raw_measurements(self):
        self.assertEqual(check(self.root)['svg_figures'], 3)

    def test_missing_local_link_is_rejected(self):
        (self.root / 'DESIGN.md').write_text('[missing](docs/missing.md)')
        with self.assertRaisesRegex(ValueError, 'missing.md'):
            check(self.root)

    def test_invalid_svg_is_rejected(self):
        (self.root / 'assets/graphs/m5-public.svg').write_text('<svg>')
        with self.assertRaisesRegex(ValueError, 'SVG'):
            check(self.root)

    def test_readme_must_embed_selected_figure(self):
        guide = self.root / 'README.md'
        guide.write_text(guide.read_text().replace('![figure](assets/graphs/gcp-public.svg)', ''))
        with self.assertRaisesRegex(ValueError, 'README.*gcp-public'):
            check(self.root)

    def test_reference_and_encoded_links_are_checked(self):
        (self.root / 'DESIGN.md').write_text('[reference][target]\n\n[target]: docs/missing%20file.md')
        with self.assertRaisesRegex(ValueError, 'missing file.md'):
            check(self.root)


class ExternalInputTests(unittest.TestCase):
    def rows(self, platforms=('m5', 'wasm')):
        return [dict(platform=platform, cache=cache, backend=backend, operation=operation,
                     decoded_bytes=str(size), warm_ns='100', process_min_ns='90', process_max_ns='110',
                     clock='elapsed' if platform == 'wasm' else 'process CPU',
                     measurement_date='2026-11-05', source_commit='a' * 40)
                for platform in platforms for backend, cache, _ in SERIES
                for operation in ['encode', 'decode'] for size in TABLE_SIZES
                if backend != 'five8' or size in (32, 64)]

    def sizes(self, directory, values):
        """A sizes.csv with an empty probe and BACKEND: (code, readonly, wasm code, wasm data)."""
        path = Path(directory) / f'sizes-{len(list(Path(directory).iterdir()))}.csv'
        fields = ['backend', 'direction', 'kind', 'code_bytes', 'readonly_bytes',
                  'wasm_code_section_bytes', 'wasm_data_section_bytes']
        with path.open('w', newline='') as stream:
            writer = csv.writer(stream)
            writer.writerow(fields)
            for backend, sizes in {'empty': (1000, 1000, 1000, 1000), **values}.items():
                writer.writerow([backend, 'both', 'cdylib', *sizes])
        return path

    def test_tables_bold_minima_and_dash_unmeasured_cells(self):
        rows = self.rows()
        next(row for row in rows if row['backend'] == 'bs58' and row['decoded_bytes'] == '32').update(
            warm_ns='50', process_min_ns='40')
        with tempfile.TemporaryDirectory() as directory:
            deltas = size_deltas({'m5': self.sizes(directory, {'auto': (2024, 3048, 0, 0)}),
                                  'wasm': self.sizes(directory, {'auto': (0, 0, 4072, 5096)})})
        output = tables(rows, deltas)
        self.assertIn('### WebAssembly on Apple M5 Pro (Node/V8)', output)
        self.assertNotIn('AMD EPYC', output)
        self.assertIn('| 32 B | Encode: 100 ns<br>Decode: **100 ns** | Encode: 100 ns<br>Decode: **100 ns** | Encode: 100 ns<br>Decode: **100 ns** | Encode: **50 ns**<br>Decode: **100 ns** | Encode: 100 ns<br>Decode: **100 ns** |', output)
        self.assertIn('| 512 B | Encode: **100 ns**<br>Decode: **100 ns** | Encode: **100 ns**<br>Decode: **100 ns** | Encode: **100 ns**<br>Decode: **100 ns** | Encode: **100 ns**<br>Decode: **100 ns** | Encode: -<br>Decode: - |', output)
        self.assertIn('| Auto | 1.0 KiB / 2.0 KiB | 3.0 KiB / 4.0 KiB |', output)
        self.assertIn('| bs58 | - | - |', output)

    def test_size_cohorts_need_one_empty_probe(self):
        with tempfile.TemporaryDirectory() as directory:
            path = self.sizes(directory, {'auto': (1, 1, 1, 1)})
            path.write_text(path.read_text().replace('empty', 'auto'))
            with self.assertRaisesRegex(ValueError, 'empty'):
                size_deltas({'m5': path})
            with self.assertRaisesRegex(ValueError, 'cohort'):
                size_deltas({'arm': self.sizes(directory, {})})

    def test_invalid_rows_are_rejected(self):
        for changes in [dict(warm_ns='nan'), dict(process_max_ns='80'), dict(warm_ns=''),
                        dict(platform='unknown'), dict(clock='elapsed'),
                        dict(measurement_date='2026-10-29'), dict(source_commit='b' * 40),
                        dict(lto='off'), dict(wasm_isa='SIMD128')]:
            with self.subTest(changes=changes):
                rows = self.rows()
                rows[0].update(changes)
                with self.assertRaises(ValueError):
                    timing_cells(rows)

    def test_copy_ranges_are_checked(self):
        rows = self.rows()
        rows[0].update(copies='4', copy_min_ns='95', copy_max_ns='105')
        timing_cells(rows)
        for changes in [dict(copy_min_ns='101'), dict(copy_max_ns='111'), dict(copy_min_ns='x')]:
            with self.subTest(changes=changes):
                rows[0].update(dict(copies='4', copy_min_ns='95', copy_max_ns='105') | changes)
                with self.assertRaises(ValueError):
                    timing_cells(rows)

    def test_duplicate_measurements_are_rejected(self):
        rows = self.rows()
        with self.assertRaisesRegex(ValueError, 'Duplicate timing'):
            timing_cells(rows + [rows[0]])

    def test_renderer_requires_explicit_inputs(self):
        result = subprocess.run([sys.executable, str(Path(__file__).with_name('render_current.py')), '--help'],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('--data', result.stdout)
        self.assertIn('--sizes', result.stdout)

    def test_renderer_emits_linear_svg_and_tables(self):
        import xml.etree.ElementTree as ET

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = []
            for size in [0, 32, 64, 512, 4096, 65536, 131072, 1048576, 4194304]:
                for operation in ['encode', 'decode']:
                    for backend, policy, scale in [('auto', 'default', 25.0), ('auto', 'cache', 24.0),
                                                   ('no-alloc', 'default', 400.0), ('bs58', 'default', 60000.0),
                                                   ('five8', 'default', 100.0)]:
                        if backend == 'five8' and size not in (32, 64):
                            continue
                        if backend in ('no-alloc', 'bs58') and size > 65536:
                            continue
                        warm = max(1.0, scale * size)
                        rows.append(dict(
                            platform='m5', cache=policy, backend=backend, operation=operation,
                            decoded_bytes=str(size), warm_ns=f'{warm}', process_min_ns=f'{warm * 0.95}',
                            process_max_ns=f'{warm * 1.05}', clock='process CPU', copies='3',
                            copy_min_ns=f'{warm * 0.98}', copy_max_ns=f'{warm * 1.02}', lto='fat',
                            wasm_isa='', measurement_date='2026-12-02', source_commit='a' * 40,
                        ))
            data_path = root / 'm5.csv'
            with data_path.open('w', newline='') as stream:
                writer = csv.DictWriter(stream, fieldnames=list(rows[0].keys()))
                writer.writeheader()
                writer.writerows(rows)
            sizes_default = self.sizes(root, {'auto': (2024, 3048, 0, 0), 'no-alloc': (1500, 1500, 0, 0)})
            sizes_cache = self.sizes(root, {'auto': (2500, 3500, 0, 0)})
            out_dir = root / 'rendered'
            result = subprocess.run([
                sys.executable, str(Path(__file__).with_name('render_current.py')),
                '--data', str(data_path),
                '--sizes', f'm5={sizes_default}', f'm5+cache={sizes_cache}',
                '--output', str(out_dir),
            ], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            svg_path = out_dir / 'm5-public.svg'
            self.assertTrue(svg_path.is_file())
            self.assertTrue((out_dir / 'public-tables.md').is_file())
            svg_text = svg_path.read_text(encoding='utf-8')
            svg_root = ET.fromstring(svg_text.encode('utf-8'))
            self.assertEqual(svg_root.tag, '{http://www.w3.org/2000/svg}svg')
            self.assertFalse(svg_root.findall('.//{http://www.w3.org/2000/svg}script'))
            self.assertIn('0 – 128 KiB', svg_text)
            self.assertIn('O(n log² n)', svg_text)
            self.assertIn('O(n²)', svg_text)
            self.assertIn('bs58 (O(n²)) exits', svg_text)


if __name__ == '__main__':
    unittest.main()
