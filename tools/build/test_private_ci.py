"""Offline contract tests: synthetic source trees, mocked visibility, local bare Git."""
import io
import base64
import json
import tarfile
import zipfile
import os
from pathlib import Path
import subprocess
import sys
import textwrap
import tempfile
import unittest
from unittest.mock import Mock, patch

import private_ci as ci


class NativeRelocationRunnerTests(unittest.TestCase):
    def test_exact_commands_isolation_and_retained_failure_evidence(self):
        from contextlib import redirect_stdout
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            scripts = root / 'assets/scripts'
            scripts.mkdir(parents=True)
            binary = root / 'codex.exe'
            binary.write_bytes(b'not executed by this fake fixture')
            test = scripts / 'test_team_store_relocation.py'
            test.write_text(textwrap.dedent("""
                import json, os, pathlib, sys
                scratch = pathlib.Path(os.environ['PIRA_RELOCATION_TEST_SCRATCH'])
                assert 'OPENAI_API_KEY' not in os.environ
                assert 'GITHUB_TOKEN' not in os.environ
                assert 'HTTP_PROXY' not in os.environ
                assert pathlib.Path.home() == scratch / 'home'
                assert pathlib.Path(os.environ['CODEX_HOME']) == scratch / 'home/codex'
                assert os.environ['PYTHONDONTWRITEBYTECODE'] == '1'
                assert pathlib.Path(os.environ['TMP']) == scratch / 'home'
                if '--native' in sys.argv:
                    expected = ['--native', '--completed-turns', '--scratch', str(scratch),
                                '--binary', str(pathlib.Path(__file__).resolve().parents[2] / 'codex.exe')]
                    assert sys.argv[1:] == expected, sys.argv
                    (scratch / 'result.json').write_text(json.dumps({'status':'synthetic'}))
                    (scratch / 'native.stderr').write_text('::error::synthetic stderr')
                    (scratch / 'auth.json').write_text('MUST_NOT_REPLAY')
                    print('completed native fake fixture')
                    raise SystemExit(2 if scratch.name == 'native-fail' else 0)
                assert sys.argv[1:] == ['-v']
                print('deterministic fake fixture')
                raise SystemExit(1 if scratch.name == 'suite-fail' else 0)
            """), encoding='utf-8')
            for name in ('success', 'native-fail', 'suite-fail'):
                with self.subTest(name=name), patch.dict(os.environ, {
                    'OPENAI_API_KEY':'synthetic', 'GITHUB_TOKEN':'synthetic',
                    'HTTP_PROXY':'http://invalid', 'CODEX_HOME':'not-used',
                }):
                    output = io.StringIO()
                    with redirect_stdout(output):
                        if name == 'success':
                            ci.native_relocation(root / name, binary, root)
                        else:
                            with self.assertRaisesRegex(RuntimeError, 'exit [12]'):
                                ci.native_relocation(root / name, binary, root)
                    evidence = output.getvalue()
                    self.assertIn('completed native fake fixture', evidence)
                    self.assertIn('deterministic fake fixture', evidence)
                    self.assertIn('fixture: "::error::synthetic stderr"', evidence)
                    self.assertNotIn('MUST_NOT_REPLAY', evidence)
                    self.assertTrue((root / name / 'result.json').is_file())
            with patch.object(ci.subprocess, 'run') as run:
                with self.assertRaises(FileExistsError):
                    ci.native_relocation(root / 'success', binary, root)
                run.assert_not_called()

    def test_timeout_is_failure_and_still_runs_other_required_suite(self):
        from contextlib import redirect_stdout
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / 'codex'
            binary.touch()
            with patch.object(ci.subprocess, 'run', side_effect=[
                subprocess.TimeoutExpired('fixture', 480), subprocess.CompletedProcess([], 0)
            ]) as run, redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(RuntimeError, 'timed out'):
                    ci.native_relocation(root / 'evidence', binary, root)
                self.assertEqual(run.call_count, 2)


class PrivateCITests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name).resolve()
        self.root = self.base / 'source'
        self.root.mkdir()
        files = {
            'AGENTS.md': b'fixture policy\r\n', 'modules/CODING_STYLE.md': b'fixture style',
            'modules/DESIGN.md': b'canonical design policy\r\n',
            'modules/SCIENTIFIC_WRITING.md': b'canonical writing policy\r\n',
            'tools/Cargo.toml': b'[workspace]\n', 'tools/Cargo.lock': b'lock',
            '.github/workflows/build-pira-tool-bundles.yml':
                b'uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n',
            'assets/scripts/setup_pira_tools.py': b'import setup_pira_stores',
            'assets/scripts/test_setup_pira_tools.py': b'# fixture',
            'assets/scripts/setup_pira_claude.py': b'# Claude setup fixture',
            'assets/scripts/setup_pira_claude_runtime.py': b'# Claude runtime fixture\r\n',
            'assets/scripts/test_setup_pira_claude.py': b'# Claude setup tests',
            'assets/scripts/test_python_bootstrap.py': b'# wrapper tests',
            'assets/scripts/setup_pira.sh': b'# shell wrapper',
            'assets/scripts/setup_pira.ps1': b'# PowerShell wrapper',
            'assets/scripts/lib/pira_python_bootstrap.sh': b'# shell bootstrap',
            'assets/scripts/lib/pira_python_bootstrap.ps1': b'# PowerShell bootstrap',
            'assets/scripts/retire_pira_audio.py': b'# retirement helper fixture',
            'assets/scripts/test_retire_pira_audio.py': b'# retirement test fixture',
            'assets/scripts/setup_pira_stores.py': b'import migrate_pira_stores\nimport setup_migration_choices',
            'assets/scripts/setup_migration_choices.py': b'# receipt helper fixture',
            'assets/scripts/test_setup_migration_choices.py': b'import setup_migration_choices',
            'assets/scripts/migrate_pira_stores.py': b'# migration fixture',
            'assets/scripts/test_migrate_pira_stores.py': b'# migration test fixture',
            'assets/scripts/setup_pira.py': b'import setup_pira_stores',
            'assets/scripts/test_setup_pira.py': b'# unified fixture',
            'assets/scripts/test_setup_pira_stores.py': b'# store fixture',
            'assets/scripts/setup_pira_communication.py': b'# communication setup\r\n',
            'assets/scripts/test_setup_pira_communication.py': b'# communication tests\r\n',
            'assets/COMMUNICATION_AGENTS_TEMPLATE.md': b'# communication agents\r\n',
            'assets/COMMUNICATION_WORKBOOK_TEMPLATE.md': b'# communication workbook\r\n',
            'assets/scripts/team_store_relocation.py': b'# helper fixture',
            'assets/scripts/test_team_store_relocation.py': b'# helper tests',
            'assets/scripts/team_relocation_fixture.py': b'# native fixture',
            'tools/build/private_ci.py': b'# provisioning helper',
            'tools/src/pira_team/runtime/tests/fixtures/tier.py': b'# maintained tier fixture\r\n',
            'tools/src/pira_team/runtime/tests/tier_control.rs': b'const T: &str = include_str!("fixtures/tier.py");\n',
            'tools/src/pira_write_check/help.md': b'checker help\r\n',
            'tools/src/pira_write_check/lexicon.json': b'{"scope": ["only"]}\r\n',
            'tools/crates/pira_write_check/tests/evaluation.json': b'[]\r\n',
            'tools/crates/pira_write_check/tests/test_cli_parity.py': b'# optional oracle parity',
            'tools/dev/pira_write_check/check.py': b'# retained oracle',
            'tools/dev/pira_write_check/lexicon.json': b'{"scope": ["only"]}\r\n',
            'tools/dev/pira_write_check/benchmark.py': b'# benchmark helper\r\n',
            'tools/dev/pira_write_check/test_benchmark.py': b'# safe benchmark tests\r\n',
            'assets/LEGACY_LIST.md': b'# fixture legacy list',
            'tools/select_tool_for_platform.py': b'# fixture',
        }
        for tool in ci.TOOLS:
            files[f'tools/crates/{tool}/Cargo.toml'] = b'[package]\n'
            files[f'tools/src/{tool}/lib.rs'] = b'// fixture\r\n'
            files[f'tools/crates/{tool}/tests/check.rs'] = b'// test'
        for name in ci.POLICIES:
            files[f'tools/src/pira_team/{name}'] = b'policy'
        files['tools/src/pira_team/lib.rs'] = (
            b'const S: &str = include_str!("docs/main.md");\n'
            b'const DESIGN: &str = include_str!("../../../modules/DESIGN.md");')
        self.files = files
        for name, content in files.items():
            self.write(name, content)
        ci.git(self.root, 'init', '--template=')
        ci.git(self.root, 'add', '.')
        ci.git(self.root, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
               '-c', 'commit.gpgSign=false', 'commit', '-m', 'fixture')

    def write(self, name, content):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)

    def stage(self, tools=ci.TOOLS):
        destination = self.base / 'stage'
        destination.mkdir()
        with patch.object(ci.tempfile, 'mkdtemp', return_value=str(destination)):
            self.result = ci.stage(self.root, tools)
        return destination

    def test_five_tool_inventory_matrix_and_retired_tool_rejection(self):
        expected = ('pira_ctx', 'pira_dec', 'pira_nav', 'pira_team', 'pira_write_check')
        self.assertEqual(ci.TOOLS, expected)
        for tool in expected:
            self.write(f'tools/src/{tool}/lib.rs',
                       f'pub const TOOL: &str = "{tool}";\r\n'.encode())
        data = ci.verify(self.stage())
        self.assertEqual(self.result['tested_tools'], list(expected))
        self.assertEqual(set(self.result['per_tool_file_counts']), set(expected))
        workflow = data[ci.WORKFLOW].decode()
        self.assertIn('crate: ' + json.dumps(list(expected)), workflow)
        self.assertIn('on:\n  workflow_dispatch:\npermissions:', workflow)
        for tool in expected:
            with self.subTest(tool=tool):
                self.assertGreater(self.result['per_tool_file_counts'][tool], 0)
                self.assertIn(f'tools/crates/{tool}/Cargo.toml', data)
                self.assertIn(f'tools/crates/{tool}/tests/check.rs', data)
                self.assertEqual(data[f'tools/src/{tool}/lib.rs'],
                                 f'pub const TOOL: &str = "{tool}";\r\n'.encode())
        self.assertFalse(any('pira_svg_check' in name or name.endswith('.svg') for name in data))
        for retired in ('pira_svg_check', 'FONTCONFIG_FILE', 'fonts-dejavu', 'apt-get', 'dpkg-deb'):
            self.assertNotIn(retired, workflow)
        with self.assertRaisesRegex(ValueError, 'known test tool'):
            ci.stage(self.root, ('pira_svg_check',))

    def test_team_runtime_includes_are_explicit_and_byte_preserving(self):
        self.write('tools/src/pira_team/unselected.py', b'not a reviewed runtime fixture')
        schemas = ('harness/codex/goal_contract.json', 'harness/codex/goal_control_contract.json')
        for schema in schemas:
            name = f'tools/src/pira_team/{schema}'
            self.write(name, b'{"methods": []}\r\n')
        name = 'tools/src/pira_team/lib.rs'
        self.write(name, self.files[name] + b'\n' + b'\n'.join(
            f'const GOAL_{i}: &str = include_str!("{schema}");'.encode()
            for i, schema in enumerate(schemas)
        ))
        data = ci.verify(self.stage())
        name = 'tools/src/pira_team/runtime/tests/fixtures/tier.py'
        self.assertEqual(data[name], self.files[name])
        for schema in schemas:
            self.assertEqual(data[f'tools/src/pira_team/{schema}'], b'{"methods": []}\r\n')
        self.assertNotIn('tools/src/pira_team/unselected.py', data)

    def test_checker_snapshot_inputs_and_native_matrix(self):
        self.write('tools/src/pira_write_check/lib.rs', b'include_str!("lexicon.json"); include_str!("help.md");')
        self.write('tools/crates/pira_write_check/tests/check.rs', b'include_str!("evaluation.json");')
        self.write('tools/dev/pira_write_check/private.json', b'not selected')
        data = ci.verify(self.stage())
        for name in ('tools/src/pira_write_check/lexicon.json',
                     'tools/src/pira_write_check/help.md',
                     'tools/crates/pira_write_check/tests/evaluation.json',
                     'tools/crates/pira_write_check/tests/test_cli_parity.py',
                     'tools/dev/pira_write_check/check.py',
                     'tools/dev/pira_write_check/lexicon.json',
                     'modules/SCIENTIFIC_WRITING.md'):
            self.assertEqual(data[name], self.files[name])
        self.assertNotIn('tools/dev/pira_write_check/private.json', data)
        self.assertEqual(self.result['tested_tools'],
                         ['pira_ctx', 'pira_dec', 'pira_nav', 'pira_team', 'pira_write_check'])
        workflow = data['.github/workflows/private-pira-tests.yml'].decode()
        self.assertIn('os: [ubuntu-latest, windows-latest]', workflow)
        self.assertIn('- os: macos-latest\n            crate: pira_write_check', workflow)
        self.assertEqual(workflow.count('- os: macos-latest'), 2)
        self.assertNotIn('@TEST_', workflow)
        self.assertIn('cargo test --locked --no-fail-fast --manifest-path tools/Cargo.toml -p ${{ matrix.crate }}', workflow)
        step = workflow.split('- name: Native writing checker parity and release tests', 1)[1].split('\n      - name:', 1)[0]
        self.assertIn("if: matrix.crate == 'pira_write_check'", step)
        self.assertNotIn('continue-on-error', step)
        self.assertIn('cargo fmt --manifest-path tools/Cargo.toml -p pira_write_check -- --check', step)
        self.assertIn('cargo test --locked --release --manifest-path tools/Cargo.toml -p pira_write_check', step)
        for profile in ('', '--release '):
            self.assertIn(f'cargo build --locked {profile}--manifest-path tools/Cargo.toml -p pira_write_check', step)
        # Independent baseline gates must not become conditional on checker selection.
        for job in ('setup', 'native_relocation'):
            self.assertIn(f'  {job}:\n    if: github.event.repository.private == true\n', workflow)

    def test_checker_benchmark_dependencies_and_safe_test_step(self):
        names = ('tools/dev/pira_write_check/benchmark.py',
                 'tools/dev/pira_write_check/test_benchmark.py')
        neighbor = 'tools/dev/pira_write_check/benchmark_private.py'
        self.write(neighbor, b'not selected')
        data = ci.verify(self.stage(('pira_write_check',)))
        for name in names:
            self.assertEqual(data[name], self.files[name])
        self.assertNotIn(neighbor, data)
        workflow = data['.github/workflows/private-pira-tests.yml'].decode()
        command = 'python -B tools/dev/pira_write_check/test_benchmark.py -v'
        self.assertEqual(workflow.count(command), 1)
        step = workflow.split('- name: Safe writing benchmark work-directory regressions', 1)[1].split('\n      - name:', 1)[0]
        self.assertEqual(step.strip(), "if: matrix.crate == 'pira_write_check'\n        run: " + command)
        for name in names:
            with self.subTest(missing=name):
                path = self.root / name
                path.unlink()
                try:
                    with self.assertRaises(FileNotFoundError) as failure:
                        ci.stage(self.root)
                    self.assertEqual(Path(failure.exception.filename), path)
                finally:
                    path.write_bytes(self.files[name])

    def test_checker_subset_without_oracle_retains_lexical_fixtures(self):
        for name in ('tools/dev/pira_write_check/check.py', 'tools/dev/pira_write_check/lexicon.json'):
            (self.root / name).unlink()
        data = ci.verify(self.stage(('pira_write_check',)))
        self.assertNotIn('tools/dev/pira_write_check/check.py', data)
        self.assertNotIn('tools/dev/pira_write_check/lexicon.json', data)
        self.assertIn('tools/crates/pira_write_check/tests/evaluation.json', data)
        workflow = data['.github/workflows/private-pira-tests.yml'].decode()
        self.assertIn('crate: ["pira_write_check"]', workflow)
        self.assertIn('macos-latest', workflow)

    def test_team_native_parity_matrix(self):
        workflow = (self.stage(('pira_team',)) / '.github/workflows/private-pira-tests.yml').read_text()
        self.assertIn('- os: macos-latest\n            crate: pira_team', workflow)
        self.assertIn('Native fake-backend contracts including mixed 100-launch parity', workflow)
        self.assertIn('python -B tools/crates/pira_team/tests/native_ci.py', workflow)
        self.assertNotIn('continue-on-error', workflow)

    def test_nonchecker_subset_does_not_add_macos(self):
        workflow = (self.stage(('pira_ctx',)) / '.github/workflows/private-pira-tests.yml').read_text()
        self.assertNotIn('- os: macos-latest', workflow)
        self.assertNotIn('@TEST_', workflow)

    def test_missing_required_checker_inventory_fails_staging(self):
        for name in ('tools/src/pira_write_check/lexicon.json',
                     'tools/src/pira_write_check/help.md',
                     'tools/crates/pira_write_check/tests/evaluation.json'):
            with self.subTest(name=name):
                path = self.root / name
                path.unlink()
                try:
                    with self.assertRaises(FileNotFoundError):
                        ci.stage(self.root)
                finally:
                    path.write_bytes(self.files[name])

    def test_checker_parity_selects_each_native_profile_and_propagates_failure(self):
        workflow = (self.stage(('pira_write_check',)) / '.github/workflows/private-pira-tests.yml').read_text()
        code = textwrap.dedent(workflow.split("<<'PY_CHECKER'\n", 1)[1].split('\n          PY_CHECKER', 1)[0])
        for system in ('darwin', 'linux', 'win32'):
            binary_name = 'pira_write_check.exe' if system == 'win32' else 'pira_write_check'
            binaries = []
            for profile in ('debug', 'release'):
                binary = self.base / 'target' / profile / binary_name
                binary.parent.mkdir(parents=True, exist_ok=True)
                binary.touch()  # Inert fixture, not a copied or executed binary.
                binaries.append(binary.resolve())
            def resolve(path, *, strict=False):
                self.assertTrue(strict)
                self.assertIn(path, [Path('tools/target') / profile / binary_name
                                     for profile in ('debug', 'release')])
                return self.base / 'target' / path.parent.name / binary_name
            for fails in (False, True):
                with self.subTest(system=system, fails=fails), \
                        patch.object(sys, 'platform', system), \
                        patch.object(Path, 'resolve', autospec=True, side_effect=resolve), \
                        patch.object(subprocess, 'run', side_effect=(
                            [subprocess.CompletedProcess([], 0), subprocess.CalledProcessError(1, 'parity')]
                            if fails else [subprocess.CompletedProcess([], 0)] * 2)) as run:
                    if fails:
                        with self.assertRaises(subprocess.CalledProcessError):
                            exec(code, {})
                    else:
                        exec(code, {})
                    self.assertEqual(run.call_count, 2)
                    for call, binary in zip(run.call_args_list, binaries):
                        self.assertEqual(call.args[0], [sys.executable, '-B', '-m', 'unittest', 'discover',
                            '-s', 'tools/crates/pira_write_check/tests', '-p', 'test_cli_parity.py', '-v'])
                        self.assertEqual(call.kwargs['env']['PIRA_WRITE_CHECK_BIN'], str(binary))
                        self.assertTrue(call.kwargs['check'])

    def test_current_native_team_gate_requires_setup_and_both_rust_checks_on_each_host(self):
        from contextlib import redirect_stdout
        stage = self.stage(('pira_team',))
        workflow = (stage / '.github/workflows/private-pira-tests.yml').read_text()
        step = workflow.split('- name: Required current native Team and setup checks', 1)[1].split('\n      - name:', 1)[0]
        self.assertIn("if: matrix.crate == 'pira_team' && matrix.os != 'macos-latest'\n", step)
        self.assertNotIn('continue-on-error', step)
        code = textwrap.dedent(step.split("<<'PY_NATIVE'\n", 1)[1].split('\n          PY_NATIVE', 1)[0])
        required = [
            'backend::tests::installed_native_schema_supports_team_requests',
            'tests::installed_native_launcher_preserves_exact_untrusted_project_keys',
        ]
        passing = ''.join(f'test {name} ... ok\n' for name in required)
        for system, scenario in ((system, scenario) for system in ('linux', 'win32')
                                 for scenario in ('success', 'setup-failed', 'setup-timeout',
                                                  'absent', 'missing', 'ignored', 'failed', 'timeout')):
            with self.subTest(system=system, scenario=scenario):
                binary = self.base / system / scenario / ('codex-pinned.exe' if system == 'win32' else 'codex')
                binary.parent.mkdir(parents=True)
                binary.write_bytes(b'inert fixture; never executed')
                calls = []
                def run(command, **options):
                    calls.append(command)
                    if command[0] == 'cargo':
                        self.assertIn('--locked', command)
                        self.assertIn('--no-run', command)
                        return subprocess.CompletedProcess(command, 0, stdout=json.dumps({
                            'reason':'compiler-artifact', 'profile':{'test':True},
                            'executable':str(self.base / 'team-tests.exe'),
                        }) + '\n')
                    environment = options['env']
                    for key in ('OPENAI_API_KEY', 'GITHUB_TOKEN', 'CODEX_THREAD_ID', 'HTTP_PROXY'):
                        self.assertNotIn(key, environment)
                    self.assertEqual(environment['HOME'], environment['CODEX_HOME'])
                    self.assertEqual(environment['TMP'], environment['HOME'])
                    self.assertTrue(Path(environment['HOME']).is_dir())
                    self.assertEqual(environment['PATH'].split(os.pathsep)[0], str(binary.parent))
                    if command[0] == sys.executable:
                        self.assertEqual(command[1:3], ['-B', '-c'])
                        self.assertEqual(command[-1], str(binary))
                        self.assertEqual(options['stdin'], subprocess.DEVNULL)
                        self.assertEqual(options['timeout'], 60)
                        self.assertTrue(options['check'])
                        setup = Mock()
                        with patch.dict(sys.modules, {'setup_pira_tools': setup}), \
                                patch.object(sys, 'argv', ['-c', str(binary)]), \
                                patch.object(sys, 'path', list(sys.path)):
                            exec(command[3], {})
                        setup.check_team_runtime.assert_called_once_with(['pira_team'], str(binary))
                        if scenario == 'setup-failed':
                            raise subprocess.CalledProcessError(1, command)
                        if scenario == 'setup-timeout':
                            raise subprocess.TimeoutExpired(command, 60)
                        return subprocess.CompletedProcess(command, 0)
                    self.assertIn('--ignored', command)
                    self.assertEqual(options['timeout'], 180)
                    if scenario == 'timeout':
                        raise subprocess.TimeoutExpired(command, 180)
                    output = {'absent':'running 0 tests\n',
                              'missing':f'test {required[0]} ... ok\n',
                              'ignored':passing.replace(' ... ok', ' ... ignored')}.get(scenario, passing)
                    return subprocess.CompletedProcess(command, 1 if scenario == 'failed' else 0, stdout=output)
                with patch.object(ci, 'provision_codex', return_value=binary) as provision, \
                        patch.object(sys, 'platform', system), \
                        patch.object(subprocess, 'run', side_effect=run), \
                        patch.dict(os.environ, {'RUNNER_TEMP':str(self.base),
                            'OPENAI_API_KEY':'synthetic', 'GITHUB_TOKEN':'synthetic',
                            'CODEX_THREAD_ID':'synthetic', 'HTTP_PROXY':'http://invalid'}), \
                        redirect_stdout(io.StringIO()):
                    if scenario == 'success':
                        exec(code, {})
                    else:
                        with self.assertRaises((SystemExit, subprocess.CalledProcessError, subprocess.TimeoutExpired)):
                            exec(code, {})
                provision.assert_called_once_with(self.base / 'pira-team-native-codex', profile='team')
                self.assertEqual(len(calls), 2 if scenario.startswith('setup-') else 3)
                self.assertEqual(binary.with_name('codex.exe').exists(), system == 'win32')
        historical = workflow.split('  native_relocation:\n', 1)[1]
        self.assertIn('Codex 0.161.0', historical)
        self.assertIn('private_ci.py provision-codex --directory', historical)
        self.assertNotIn("profile='team'", historical)

    def test_team_policy_include_closure_and_explicit_markdown_allowlist(self):
        policies = ('main.md', 'coordinator.md', 'implementation.md', 'review.md',
                    'assignment_contract.md', 'continue_task.md', 'edit_authority.md', 'fix_task.md',
                    'handoff.md', 'help.md', 'help_commands.md', 'help_manual.md',
                    'implementation_stage.md', 'implementation_task.md',
                    'ordinary_worker.md', 'repair_stage.md', 'repair_task.md', 'review_stage.md',
                    'writing_application.md')
        expected = {}
        includes = []
        for name in policies:
            path = 'tools/src/pira_team/docs/' + name
            expected[path] = name.encode() + b' policy\r\n'
            self.write(path, expected[path])
            includes.append(f'include_str!("docs/{name}");')
            self.write('tools/src/pira_team/' + name, b'obsolete policy path')
        for name in ('backend_contract.json', 'worker_profiles.json'):
            path = 'tools/src/pira_team/' + name
            expected[path] = self.files[path]
            includes.append(f'include_str!("{name}");')
        for module in ('DESIGN.md', 'SCIENTIFIC_WRITING.md'):
            path = 'modules/' + module
            expected[path] = self.files[path]
            includes.append(f'include_str!("../../../{path}");')
        self.write('tools/src/pira_team/lib.rs', '\n'.join(includes).encode())
        obsolete = 'modules/PUBLIC_FIGURE_STYLE.md'
        self.write(obsolete, b'obsolete module must not be bundled')
        unselected = 'tools/src/pira_team/docs/unselected.md'
        self.write(unselected, b'not a bundled runtime policy')
        data = ci.verify(self.stage(('pira_team',)))
        for name, content in expected.items():
            with self.subTest(name=name):
                self.assertEqual(data[name], content)
        self.assertNotIn(unselected, data)
        self.assertNotIn(obsolete, data)
        self.assertEqual({name for name in data if name.startswith('tools/src/pira_team/docs/')},
                         {'tools/src/pira_team/docs/' + name for name in policies})
        for name in policies:
            with self.subTest(old_path=name):
                self.assertNotIn('tools/src/pira_team/' + name, data)
        for name in ('backend_contract.json', 'worker_profiles.json'):
            self.assertNotIn('tools/src/pira_team/docs/' + name, data)


    def test_staging_exclusions_dependencies_bytes_and_provenance(self):
        excluded = ['tools/src/pira_ctx/stores/private.rs',
                    'tools/src/pira_ctx/debug/private.rs',
                    'tools/crates/pira_team/tests/live_smoke.py',
                    'tools/crates/pira_team/tests/__pycache__/private.py',
                    'tools/crates/pira_team/tests/benchmark_private.py',
                    'tools/auth.json', 'tools/src/pira_team/profile.json',
                    'assets/scripts/auth.json', 'assets/scripts/test_unselected_private.py',
                    'assets/scripts/debug/private.py']
        for name in excluded:
            self.write(name, b'excluded')
        self.write('tools/src/pira_ctx/lib.rs', b'// dirty\r\n')
        before = ci.git(self.root, 'status', '--porcelain=v1', '-z').stdout
        stage = self.stage(('pira_ctx',))
        data = ci.verify(stage)
        self.assertIn('tools/src/pira_team/worker_profiles.json', data)
        self.assertIn('modules/DESIGN.md', data)
        for name in excluded:
            self.assertNotIn(name, data)
        expected_sources = set(self.files) - {'.github/workflows/build-pira-tool-bundles.yml'}
        self.assertEqual({path.as_posix() for path in ci.selected(self.root)}, expected_sources)
        self.assertEqual(set(data), expected_sources | {'SNAPSHOT_PROVENANCE.json',
            '.github/workflows/private-pira-tests.yml', '.gitattributes', 'SOURCE_SHA256SUMS'})
        for name in ci.selected(self.root):
            self.assertEqual(data[name.as_posix()], (self.root / name).read_bytes())
        self.assertTrue(self.result['original_dirty'])
        self.assertEqual(self.result['tested_tools'], ['pira_ctx'])
        self.assertEqual(before, ci.git(self.root, 'status', '--porcelain=v1', '-z').stdout)
        workflow = data['.github/workflows/private-pira-tests.yml'].decode()
        self.assertIn('crate: ["pira_ctx"]', workflow)
        self.assertIn('ubuntu-latest, windows-latest', workflow)
        self.assertNotIn('apt-get', workflow)
        self.assertNotIn('sudo', workflow)
        self.assertIn('  setup:', workflow)
        self.assertIn('  native_relocation:', workflow)
        self.assertIn('provision-codex --directory', workflow)
        self.assertIn('native-relocation --directory', workflow)
        self.assertIn('pira-relocation-codex/codex-x86_64-pc-windows-msvc.exe', workflow)
        self.assertNotIn('pending owner delivery', workflow)
        self.assertIn("pattern='test_*.py'", workflow)
        self.assertIn("sys.modules['winreg'] = None", workflow)
        self.assertNotIn("if: matrix.crate == 'pira_team'\n        run: python -m unittest", workflow)
        for name in ('setup_pira.py', 'test_setup_pira.py', 'setup_pira_tools.py',
                     'test_setup_pira_tools.py', 'setup_pira_stores.py', 'test_setup_pira_stores.py',
                     'setup_pira_claude.py', 'setup_pira_claude_runtime.py',
                     'test_setup_pira_claude.py', 'test_python_bootstrap.py',
                     'setup_pira.sh', 'setup_pira.ps1',
                     'lib/pira_python_bootstrap.sh', 'lib/pira_python_bootstrap.ps1',
                     'migrate_pira_stores.py', 'test_migrate_pira_stores.py',
                     'setup_migration_choices.py', 'test_setup_migration_choices.py',
                     'retire_pira_audio.py', 'test_retire_pira_audio.py',
                     'team_store_relocation.py', 'test_team_store_relocation.py', 'team_relocation_fixture.py'):
            self.assertIn('assets/scripts/' + name, data)
        self.assertIn("python -B tools/crates/pira_team/tests/native_ci.py", workflow)
        self.assertIn("-p pira_team -p pira_dec -p pira_ctx", workflow)
        self.assertNotIn('@CHECKOUT@', workflow)

    def test_setup_job_isolates_environment_and_requires_native_success(self):
        stage = self.stage(('pira_ctx',))
        workflow = (stage / '.github/workflows/private-pira-tests.yml').read_text()
        setup_job = workflow.split('  setup:', 1)[1].split('  native_relocation:', 1)[0]
        self.assertIn('timeout-minutes: 45', setup_job)
        self.assertIn('cargo build --locked --manifest-path tools/Cargo.toml --target-dir tools/target -p pira_ctx', setup_job)
        self.assertIn("'pira_ctx.exe' if sys.platform == 'win32' else 'pira_ctx'", setup_job)
        code = textwrap.dedent(workflow.split("python -B - <<'PY'\n", 1)[1].split("\n          PY", 1)[0])
        fixture = stage / 'assets/scripts/test_migrate_pira_stores.py'
        binary = stage / 'tools/target/debug' / ('pira_ctx.exe' if sys.platform == 'win32' else 'pira_ctx')
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b'fixture; not executed by synthetic test')
        for assertion, expected in (("self.assertTrue(True)", 0), ("self.fail('injected')", 1),
                                    ("self.skipTest('native unavailable')", 1), (None, 1)):
            with self.subTest(assertion=assertion):
                fixture.write_text('' if assertion is None else
                    "import os, pathlib, sys, tempfile, unittest\n"
                    "class MigrationTests(unittest.TestCase):\n"
                    "    def test_native_ctx_event_merge_and_post_use_rerun(self):\n"
                    "        self.assertNotIn('CODEX_HOME', os.environ)\n"
                    "        self.assertNotIn('PIRA_TEAM_DIR', os.environ)\n"
                    "        self.assertNotIn('OPENAI_API_KEY', os.environ)\n"
                    "        self.assertTrue(pathlib.Path(os.environ['HOME']).is_dir())\n"
                    "        self.assertEqual(tempfile.gettempdir(), os.environ['HOME'])\n"
                    "        self.assertIsNone(sys.modules['winreg'])\n"
                    "        binary = pathlib.Path(os.environ['PIRA_TEST_CTX_BINARY'])\n"
                    "        self.assertTrue(binary.is_absolute() and binary.is_file())\n"
                    "        self.assertEqual(binary.parent, (pathlib.Path.cwd() / 'tools/target/debug').resolve())\n"
                    "        " + assertion + "\n")
                result = subprocess.run([sys.executable, '-B', '-c', code], cwd=stage,
                                        env=dict(os.environ, CODEX_HOME='synthetic-private',
                                                 PIRA_TEAM_DIR='synthetic-private',
                                                 OPENAI_API_KEY='synthetic', PIRA_TEST_CTX_BINARY='not-trusted'),
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected:
                    self.assertIn('Required native Ctx migration regression', result.stderr)
        binary.unlink()
        result = subprocess.run([sys.executable, '-B', '-c', code], cwd=stage,
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('FileNotFoundError', result.stderr)

    def test_communication_snapshot_bytes_and_required_dependencies(self):
        names = ('assets/scripts/setup_pira_communication.py',
                 'assets/scripts/test_setup_pira_communication.py',
                 'assets/COMMUNICATION_AGENTS_TEMPLATE.md',
                 'assets/COMMUNICATION_WORKBOOK_TEMPLATE.md')
        self.write('assets/COMMUNICATION_PRIVATE.md', b'not selected')
        data = ci.verify(self.stage(('pira_ctx',)))
        for name in names:
            self.assertEqual(data[name], self.files[name])
        self.assertNotIn('assets/COMMUNICATION_PRIVATE.md', data)
        for name in names:
            with self.subTest(missing=name):
                path = self.root / name
                path.unlink()
                try:
                    with self.assertRaises(FileNotFoundError) as failure:
                        ci.stage(self.root)
                    self.assertEqual(Path(failure.exception.filename), path)
                finally:
                    path.write_bytes(self.files[name])

    def test_missing_setup_dependency_fails_staging(self):
        for name in ('retire_pira_audio.py', 'test_retire_pira_audio.py',
                     'setup_pira_stores.py', 'setup_migration_choices.py',
                     'setup_pira_claude.py', 'setup_pira_claude_runtime.py',
                     'test_setup_pira_claude.py', 'test_python_bootstrap.py',
                     'setup_pira.sh', 'setup_pira.ps1',
                     'lib/pira_python_bootstrap.sh', 'lib/pira_python_bootstrap.ps1',
                     'test_setup_migration_choices.py'):
            with self.subTest(name=name):
                path = self.root / 'assets/scripts' / name
                original = path.read_bytes()
                path.unlink()
                try:
                    with self.assertRaises(FileNotFoundError):
                        ci.stage(self.root)
                finally:
                    path.write_bytes(original)

    def test_missing_native_fixture_fails_staging(self):
        (self.root / 'assets/scripts/team_relocation_fixture.py').unlink()
        with self.assertRaises(FileNotFoundError):
            self.stage()

    def test_missing_include_dependency(self):
        self.write('tools/src/pira_ctx/lib.rs', b'include_str!("missing.txt");')
        with self.assertRaisesRegex(RuntimeError, 'unselected include dependency'):
            self.stage()

    def test_concurrent_source_change(self):
        selected = ci.selected
        calls = 0
        def changed(root):
            nonlocal calls
            calls += 1
            if calls == 2:
                self.write('tools/src/pira_ctx/lib.rs', b'changed')
            return selected(root)
        with patch.object(ci, 'selected', side_effect=changed):
            with self.assertRaisesRegex(RuntimeError, 'source changed'):
                self.stage()

    def test_source_symlink_rejected(self):
        target = self.root / 'tools/src/pira_ctx/link.rs'
        target.symlink_to(self.root / 'tools/src/pira_ctx/lib.rs')
        with self.assertRaisesRegex(RuntimeError, 'symlink'):
            self.stage()

    def test_manifest_unsafe_duplicate_and_extraneous(self):
        stage = self.stage()
        manifest = stage / 'SOURCE_SHA256SUMS'
        original = manifest.read_bytes()
        for name in ['../outside', '/absolute', 'tools/../outside', './file',
                     'a//b', 'C:/file', 'a\\b', '.git/config']:
            with self.subTest(name=name):
                manifest.write_bytes(original + f'{"0" * 64}  {name}\n'.encode())
                with self.assertRaisesRegex(ValueError, 'unsafe'):
                    ci.verify(stage)
        manifest.write_bytes(original + original.splitlines(keepends=True)[0])
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            ci.verify(stage)
        manifest.write_bytes(original)
        (stage / 'extra').write_text('extra')
        with self.assertRaisesRegex(ValueError, 'extraneous'):
            ci.verify(stage)

    def test_hash_mismatch(self):
        stage = self.stage()
        (stage / 'AGENTS.md').write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'hash mismatch'):
            ci.verify(stage)

    def test_stage_symlink_rejected(self):
        stage = self.stage()
        (stage / 'AGENTS.md').unlink()
        (stage / 'AGENTS.md').symlink_to(self.root / 'AGENTS.md')
        with self.assertRaisesRegex(ValueError, 'linked'):
            ci.verify(stage)

    def test_privacy_fail_closed(self):
        for info in [{'private': False, 'full_name': 'owner/repo'},
                     {'private': True, 'full_name': 'other/repo'}, {}]:
            with self.subTest(info=info), patch.object(ci.subprocess, 'run', return_value=
                    subprocess.CompletedProcess([], 0, stdout=json.dumps(info))):
                with self.assertRaisesRegex(ValueError, 'non-private'):
                    ci.require_private('owner/repo')

    def test_publish_rejects_public_before_git(self):
        stage = self.stage()
        with patch.object(ci, 'require_private', side_effect=ValueError('non-private')), \
                patch.object(ci, 'git') as git:
            with self.assertRaisesRegex(ValueError, 'non-private'):
                ci.publish(stage, 'owner/repo', 'ci/new')
            git.assert_not_called()

    def publication(self, fail=False, race=False, uncertain=False):
        stage = self.stage()
        remote = self.base / 'remote.git'
        real_git = ci.git
        real_git(self.base, 'init', '--bare', '--template=', str(remote))
        before = ci.verify(stage)
        source_status = real_git(self.root, 'status', '--porcelain=v1', '-z').stdout
        def local_git(root, *args):
            args = tuple(str(remote) if a == 'https://github.com/owner/repo.git' else a for a in args)
            if args[0] == 'push' and race:
                real_git(root, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                         '-c', 'commit.gpgSign=false', 'commit', '--allow-empty', '-m', 'competing')
                real_git(root, 'push', str(remote), 'HEAD:refs/heads/ci/new')
                real_git(root, 'checkout', '--detach', 'HEAD~1')
            if args[0] == 'push' and uncertain:
                real_git(root, *args)
            if args[0] == 'push' and (fail or uncertain):
                raise subprocess.CalledProcessError(1, args, stderr=b'injected transport failure')
            return real_git(root, *args)
        with patch.object(ci, 'git', side_effect=local_git), patch.object(ci, 'require_private') as private:
            if fail or race or uncertain:
                with self.assertRaisesRegex(RuntimeError, 'stage is unchanged.*Expected commit.*ls-remote'):
                    ci.publish(stage, 'owner/repo', 'ci/new')
                if uncertain:
                    with self.assertRaisesRegex(ValueError, 'already exists'):
                        ci.publish(stage, 'owner/repo', 'ci/new')
                if fail:
                    fail = False
                    ci.publish(stage, 'owner/repo', 'ci/new')
            else:
                result = ci.publish(stage, 'owner/repo', 'ci/new')
                self.assertIn(result['commit'], real_git(self.base, 'ls-remote', str(remote)).stdout.decode())
                for name in ('AGENTS.md', 'SOURCE_SHA256SUMS'):
                    self.assertEqual(before[name], real_git(remote, 'show', f'ci/new:{name}').stdout)
                with self.assertRaisesRegex(ValueError, 'already exists'):
                    ci.publish(stage, 'owner/repo', 'ci/new')
            self.assertGreaterEqual(private.call_count, 2)
        self.assertEqual(before, ci.verify(stage))
        self.assertEqual(source_status, real_git(self.root, 'status', '--porcelain=v1', '-z').stdout)
        self.assertFalse((stage / '.git').exists())

    def test_publish_and_existing_branch(self):
        self.publication()

    def test_publish_failure_recovery(self):
        self.publication(fail=True)

    def test_publish_succeeded_but_response_lost(self):
        self.publication(uncertain=True)

    def test_visibility_rechecked_before_push(self):
        stage = self.stage()
        real_git = ci.git
        def offline_git(root, *args):
            if args[0] == 'ls-remote':
                return subprocess.CompletedProcess(args, 0, stdout=b'')
            self.assertNotEqual(args[0], 'push')
            return real_git(root, *args)
        with patch.object(ci, 'git', side_effect=offline_git), patch.object(
                ci, 'require_private', side_effect=[None, ValueError('non-private')]):
            with self.assertRaisesRegex(ValueError, 'non-private'):
                ci.publish(stage, 'owner/repo', 'ci/new')
        ci.verify(stage)

    def test_git_repository_overrides_removed(self):
        with patch.dict(os.environ, {'GIT_DIR': str(self.base / 'missing'),
                                    'GIT_INDEX_FILE': str(self.base / 'index')}):
            self.assertEqual(ci.git(self.root, 'rev-parse', '--show-toplevel').stdout.decode().strip(),
                             str(self.root.resolve()))
        self.assertFalse((self.base / 'index').exists())

    def test_branch_race_refuses_overwrite(self):
        self.publication(race=True)

    def public_source_fixture(self):
        template = Path(ci.__file__).with_name('private_ci_workflow.yml').read_bytes()
        return {'sha': ci.git(self.root, 'rev-parse', 'HEAD').stdout.decode().strip(),
                'template': template,
                'blobs': {name: ci.git_blob(content) for name, content in self.files.items()}}

    def public_release_fixture(self):
        return {'content': base64.b64encode(
            self.files['.github/workflows/build-pira-tool-bundles.yml']).decode()}

    def public_stage(self, name='public-stage'):
        destination = self.base / name
        destination.mkdir()
        source = self.public_source_fixture()
        with patch.object(ci, 'public_source', return_value=source), \
                patch.object(ci, 'github_json', return_value=self.public_release_fixture()), \
                patch.object(ci.tempfile, 'mkdtemp', return_value=str(destination)):
            ci.stage_public(self.root, ('pira_ctx',))
        return destination, source

    def rehash(self, stage):
        paths = sorted(p for p in stage.rglob('*') if p.is_file() and p.name != 'SOURCE_SHA256SUMS')
        (stage / 'SOURCE_SHA256SUMS').write_text(''.join(
            f'{ci.digest(p.read_bytes())}  {p.relative_to(stage).as_posix()}\n' for p in paths))

    def public_destination(self):
        return {'id': ci.PUBLIC_VALIDATION_ID, 'private': False, 'visibility': 'public',
                'full_name': ci.PUBLIC_VALIDATION, 'archived': False, 'default_branch': 'main'}

    def test_public_stage_is_clean_proven_manual_only_and_path_free(self):
        stage, source = self.public_stage()
        with patch.object(ci, 'github_json', return_value=self.public_release_fixture()):
            data = ci.verify_public(stage, source)
        self.assertEqual(json.loads(data['SNAPSHOT_PROVENANCE.json']), {
            'source_repository': ci.PUBLIC_SOURCE, 'source_sha': source['sha'],
            'tested_tools': ['pira_ctx']})
        workflow = data[ci.WORKFLOW].decode()
        self.assertIn('on:\n  workflow_dispatch:\npermissions:', workflow)
        self.assertNotIn('on: [push]', workflow)
        self.assertNotIn('@DESTINATION_GUARD@', workflow)
        self.assertEqual(workflow.count(f'github.event.repository.id == {ci.PUBLIC_VALIDATION_ID}'), 3)
        self.assertNotIn(str(self.root), data['SNAPSHOT_PROVENANCE.json'].decode())

    def test_always_diagnostics_require_verified_hashes(self):
        workflow = ci.verify(self.stage())[ci.WORKFLOW].decode()
        self.assertEqual(workflow.count('id: snapshot'), 3)
        for name in ('Build fake-backend test binaries',
                     'Native fake-backend contracts including mixed 100-launch parity'):
            step = workflow.split('- name: ' + name, 1)[1].split('\n      - name:', 1)[0]
            self.assertIn("if: always() && !cancelled() && steps.snapshot.outcome == 'success' "
                          "&& matrix.crate == 'pira_team'", step)

    def test_public_stage_rejects_dirty_and_untracked_before_network(self):
        for name in ('tools/src/pira_ctx/lib.rs', 'untracked.txt'):
            with self.subTest(name=name):
                original = (self.root / name).read_bytes() if (self.root / name).exists() else None
                self.write(name, b'private local change')
                with patch.object(ci, 'public_source') as network:
                    with self.assertRaisesRegex(ValueError, 'clean committed'):
                        ci.stage_public(self.root)
                    network.assert_not_called()
                if original is None:
                    (self.root / name).unlink()
                else:
                    self.write(name, original)

    def test_public_stage_rejects_ignored_allowlisted_input(self):
        name = 'tools/crates/pira_ctx/tests/private.py'
        (self.root / '.git/info').mkdir()
        (self.root / '.git/info/exclude').write_text(name + '\n')
        self.write(name, b'private ignored data')
        self.assertFalse(ci.git(self.root, 'status', '--porcelain').stdout)
        with patch.object(ci, 'public_source', return_value=self.public_source_fixture()):
            with self.assertRaisesRegex(ValueError, 'ignored or untracked'):
                ci.stage_public(self.root)

    def test_public_stage_omits_untracked_optional_oracle_without_reading_it(self):
        ci.git(self.root, 'rm', '--cached', '--', *ci.OPTIONAL_ORACLE)
        ci.git(self.root, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
               '-c', 'commit.gpgSign=false', 'commit', '-m', 'public source without retained oracle')
        (self.root / '.git/info').mkdir()
        (self.root / '.git/info/exclude').write_text('\n'.join(ci.OPTIONAL_ORACLE) + '\n')
        for name in ci.OPTIONAL_ORACLE:
            self.write(name, b'private optional development data')
        source = self.public_source_fixture()
        for name in ci.OPTIONAL_ORACLE:
            source['blobs'].pop(name)
        destination = self.base / 'public-stage'
        destination.mkdir()
        read_bytes = Path.read_bytes
        def read_public_only(path):
            self.assertNotIn(path, {self.root / name for name in ci.OPTIONAL_ORACLE})
            return read_bytes(path)
        with patch.object(ci, 'public_source', return_value=source), \
                patch.object(ci, 'github_json', return_value=self.public_release_fixture()), \
                patch.object(ci.tempfile, 'mkdtemp', return_value=str(destination)), \
                patch.object(Path, 'read_bytes', read_public_only):
            ci.stage_public(self.root, ('pira_write_check',))
        data = ci.verify(destination)
        for name in ci.OPTIONAL_ORACLE:
            self.assertNotIn(name, data)
        self.assertIn('tools/crates/pira_write_check/tests/evaluation.json', data)

    def test_public_stage_rejects_unpublished_commit(self):
        source = self.public_source_fixture()
        source['sha'] = 'a' * 40
        with patch.object(ci, 'public_source', return_value=source):
            with self.assertRaisesRegex(ValueError, 'current published'):
                ci.stage_public(self.root)

    def test_public_publish_rejects_rehashed_private_inputs_and_forged_metadata(self):
        changes = {
            'changed-source': ('tools/src/pira_ctx/lib.rs', b'private changed source'),
            'new-private-test': ('tools/crates/pira_ctx/tests/private.py', b'private test'),
            'extra-notes': ('private-notes.txt', b'private notes'),
            'push-workflow': (ci.WORKFLOW, b'on: [push]\n'),
            'private-provenance': ('SNAPSHOT_PROVENANCE.json', b'{"private_path":"not-public"}'),
            'non-object-provenance': ('SNAPSHOT_PROVENANCE.json', b'[]'),
        }
        for name, (path, content) in changes.items():
            with self.subTest(name=name):
                stage, source = self.public_stage(name)
                (stage / path).write_bytes(content)
                self.rehash(stage)
                with patch.object(ci, 'public_source', return_value=source), \
                        patch.object(ci, 'github_json', return_value=self.public_release_fixture()), \
                        patch.object(ci, 'require_public_target', return_value=self.public_destination()), \
                        patch.object(ci, 'git') as git:
                    with self.assertRaises(ValueError):
                        ci.publish_public(stage, ci.PUBLIC_VALIDATION, 'validation/new')
                    git.assert_not_called()

    def test_public_source_identity_visibility_and_manual_template_fail_closed(self):
        valid = {'id': ci.PUBLIC_SOURCE_ID, 'private': False, 'visibility': 'public',
                 'full_name': ci.PUBLIC_SOURCE}
        for field, value in [('id', 1), ('private', True), ('full_name', 'private/source')]:
            with self.subTest(field=field), patch.object(ci, 'github_json', return_value={**valid, field:value}):
                with self.assertRaisesRegex(ValueError, 'source identity'):
                    ci.public_source()
        template = b'name: old\non: [push]\n'
        for tree in [{'truncated': True, 'tree': []}, {'truncated': False, 'tree': [
                {'path': 'tools/build/private_ci_workflow.yml', 'sha': ci.git_blob(template),
                 'mode':'100644', 'type':'blob'}]}]:
            with self.subTest(tree=tree), patch.object(ci, 'github_json', side_effect=[valid,
                    {'object':{'sha':'a'*40}}, tree,
                    {'encoding':'base64', 'content':base64.b64encode(template).decode()}]):
                with self.assertRaisesRegex(ValueError, 'incomplete|manual-only'):
                    ci.public_source()

    def test_public_destination_and_default_branch_are_protected(self):
        valid = self.public_destination()
        for field, value in [('id', ci.PRIVATE_ARCHIVE_ID), ('private', True),
                             ('full_name', 'other/repo'), ('archived', True)]:
            with self.subTest(field=field), patch.object(ci, 'github_json', return_value={**valid, field:value}):
                with self.assertRaisesRegex(ValueError, 'destination identity'):
                    ci.require_public_target(ci.PUBLIC_VALIDATION)
        with self.assertRaisesRegex(ValueError, 'restricted'):
            ci.require_public_target('other/repo')
        with patch.object(ci, 'require_public_target', return_value=valid), patch.object(ci, 'verify_public') as verify:
            with self.assertRaisesRegex(ValueError, 'default seed branch'):
                ci.publish_public(self.base, ci.PUBLIC_VALIDATION, 'main')
            verify.assert_not_called()

    def test_private_archive_is_never_a_publication_destination(self):
        info = {'private':True, 'id':ci.PRIVATE_ARCHIVE_ID,
                'full_name':'AlgebraLoveme/PIRA-validation-archive'}
        with patch.object(ci.subprocess, 'run', return_value=subprocess.CompletedProcess(
                [], 0, stdout=json.dumps(info))):
            with self.assertRaisesRegex(ValueError, 'evidence-only'):
                ci.require_private(info['full_name'])

    def test_public_publish_uses_new_root_commit_and_rechecks_identity(self):
        stage, source = self.public_stage()
        remote = self.base / 'public.git'
        real_git = ci.git
        real_git(self.base, 'init', '--bare', '--template=', str(remote))
        def local_git(root, *args):
            args = tuple(str(remote) if a == f'https://github.com/{ci.PUBLIC_VALIDATION}.git' else a for a in args)
            return real_git(root, *args)
        with patch.object(ci, 'public_source', return_value=source), \
                patch.object(ci, 'github_json', return_value=self.public_release_fixture()), \
                patch.object(ci, 'require_public_target', return_value=self.public_destination()) as target, \
                patch.object(ci, 'git', side_effect=local_git):
            result = ci.publish_public(stage, ci.PUBLIC_VALIDATION, 'validation/new')
            self.assertEqual(real_git(remote, 'rev-list', '--count', result['commit']).stdout.strip(), b'1')
            self.assertGreaterEqual(target.call_count, 3)
            with self.assertRaisesRegex(ValueError, 'already exists'):
                ci.publish_public(stage, ci.PUBLIC_VALIDATION, 'validation/new')
        with patch.object(ci, 'public_source', return_value=source), \
                patch.object(ci, 'github_json', return_value=self.public_release_fixture()), \
                patch.object(ci, 'require_public_target', side_effect=[self.public_destination(),
                    self.public_destination(), ValueError('destination identity changed')]), \
                patch.object(ci, 'git', side_effect=local_git):
            with self.assertRaisesRegex(ValueError, 'identity changed'):
                ci.publish_public(stage, ci.PUBLIC_VALIDATION, 'validation/other')
        self.assertFalse(real_git(self.base, 'ls-remote', '--heads', str(remote),
                                  'refs/heads/validation/other').stdout)


class NativeCodexProvisionTests(unittest.TestCase):
    profile = 'relocation'
    version = ci.NATIVE_CODEX_VERSION
    assets = ci.NATIVE_CODEX_ASSETS
    windows_members = ci.WINDOWS_CODEX_MEMBERS
    windows_manifest = ci.WINDOWS_CODEX_MANIFEST

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.destination = self.root / "codex-bin"
        self.version_checks = []

    def archive(self, system, names=None):
        asset, _, member = self.assets[system]
        output = io.BytesIO()
        names = names or (self.windows_members if system == "win32" else [member])
        if system == "win32":
            with zipfile.ZipFile(output, "w") as package:
                for name in names:
                    payload = (json.dumps(self.windows_manifest).encode() if name == 'codex-package.json'
                               else b'' if name.endswith('/') else b'fixture binary')
                    package.writestr(name, payload)
        else:
            with tarfile.open(fileobj=output, mode="w:gz") as package:
                for name in names:
                    entry = tarfile.TarInfo(name)
                    entry.size = len(b"fixture binary")
                    package.addfile(entry, io.BytesIO(b"fixture binary"))
        return asset, member, output.getvalue()

    def provision(self, system, payload, *, expected=None, version=None):
        asset, _, member = self.assets[system]
        version = version or f'codex-cli {self.version}'
        def run(command, **kwargs):
            self.version_checks.append(command)
            self.assertEqual(command[1:], ["--version"])
            if system == 'win32':
                self.assertEqual(Path(command[0]).name, self.windows_manifest['entrypoint'])
                self.assertTrue((Path(command[0]).parent / 'codex-code-mode-host.exe').is_file())
                self.assertTrue((Path(command[0]).parent / 'codex-resources/voice/manifest.json').is_file())
            self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
            self.assertEqual(kwargs["timeout"], 15)
            self.assertNotIn("CODEX_API_KEY", kwargs["env"])
            self.assertNotIn("OPENAI_API_KEY", kwargs["env"])
            self.assertTrue(Path(kwargs["env"]["CODEX_HOME"]).is_relative_to(self.root))
            return subprocess.CompletedProcess(command, 0, version, "")
        with patch.object(ci.sys, "platform", system), patch.object(ci.platform, "machine", return_value="AMD64"), \
             patch.dict(self.assets, {system: (asset, expected or ci.digest(payload), member)}), \
             patch.dict(os.environ, {"CODEX_API_KEY": "synthetic-private", "OPENAI_API_KEY": "synthetic-private"}), \
             patch.object(ci, "urlopen", return_value=io.BytesIO(payload)) as fetch, \
             patch.object(ci.subprocess, "run", side_effect=run):
            result = ci.provision_codex(self.destination, profile=self.profile)
            fetch.assert_called_once_with(f"https://github.com/openai/codex/releases/download/rust-v{self.version}/" + asset,
                                          timeout=60)
            return result

    def test_exact_pins(self):
        self.assertEqual(ci.NATIVE_CODEX_VERSION, "0.161.0")
        self.assertEqual(ci.NATIVE_CODEX_ASSETS["linux"][1], "b1efb95097660d7f2e5a3887618a23f2ea1b0d548078bf92b0f7a5d229a0cef2")
        self.assertEqual(ci.NATIVE_CODEX_ASSETS["win32"][1], "a7493348634867c905f7298211923c57eb01dfe45400207a423c5453b190b11a")

    def test_archive_formats_are_verified_before_local_publication(self):
        for system in ("linux", "win32"):
            with self.subTest(system=system):
                self.destination = self.root / system
                _, _, payload = self.archive(system)
                binary = self.provision(system, payload)
                self.assertEqual(binary.name, "codex-x86_64-pc-windows-msvc.exe" if system == "win32" else "codex")
                self.assertEqual(binary.read_bytes(), b"fixture binary")
                if system == 'win32':
                    self.assertEqual({p.relative_to(self.destination).as_posix() + ('/' if p.is_dir() else '')
                                      for p in self.destination.rglob('*')}, set(self.windows_members))
                    self.assertEqual(json.loads((self.destination / 'codex-package.json').read_text()),
                                     self.windows_manifest)
                    self.assertEqual(len(self.windows_members), 53 if self.profile == 'relocation' else 54)
                else:
                    self.assertEqual(list(self.destination.iterdir()), [binary])
        self.assertEqual(sorted(path.name for path in self.root.iterdir()), ["linux", "win32"])

    def test_bad_digest_and_wrong_version_never_publish(self):
        _, _, payload = self.archive("linux")
        for options, message in (({"expected": "0" * 64}, "SHA-256"), ({"version": "codex-cli 0.160.0"}, "version")):
            with self.subTest(message=message), self.assertRaisesRegex(RuntimeError, message):
                self.provision("linux", payload, **options)
            self.assertEqual(list(self.root.iterdir()), [])
            self.assertEqual(len(self.version_checks), 0 if message == "SHA-256" else 1)

    def test_unexpected_members_and_links_are_rejected(self):
        for system in ("linux", "win32"):
            member = self.assets[system][2]
            for names in (["../escaped"], [member, "unexpected"]):
                with self.subTest(system=system, names=names):
                    _, _, payload = self.archive(system, names)
                    with self.assertRaisesRegex(RuntimeError, "archive member"):
                        self.provision(system, payload)
                    self.assertEqual(list(self.root.iterdir()), [])
        output = io.BytesIO()
        with tarfile.open(fileobj=output, mode="w:gz") as package:
            entry = tarfile.TarInfo(self.assets["linux"][2])
            entry.type, entry.linkname = tarfile.SYMTYPE, "../elsewhere"
            package.addfile(entry)
        with self.assertRaisesRegex(RuntimeError, "archive member"):
            self.provision("linux", output.getvalue())
        self.assertEqual(list(self.root.iterdir()), [])
        output = io.BytesIO()
        with zipfile.ZipFile(output, "w") as package:
            entry = zipfile.ZipInfo(self.assets["win32"][2])
            entry.create_system = 3
            entry.external_attr = (ci.stat.S_IFLNK | 0o777) << 16
            package.writestr(entry, "../elsewhere")
        with self.assertRaisesRegex(RuntimeError, "archive member"):
            self.provision("win32", output.getvalue())
        self.assertEqual(self.version_checks, [])
        self.assertEqual(list(self.root.iterdir()), [])

    def test_windows_complete_layout_rejects_unsafe_metadata_and_inventory(self):
        _, _, valid = self.archive('win32')
        for attack in ('duplicate', 'traversal', 'backslash', 'case-alias', 'missing',
                       'symlink', 'fifo', 'directory-bit', 'manifest', 'expanded-size'):
            with self.subTest(attack=attack):
                output = io.BytesIO()
                with zipfile.ZipFile(io.BytesIO(valid)) as original, zipfile.ZipFile(output, 'w') as package:
                    for item in original.infolist():
                        payload = original.read(item)
                        if item.filename == 'codex-code-mode-host.exe':
                            if attack == 'missing': continue
                            if attack == 'traversal': item.filename = '../codex-code-mode-host.exe'
                            if attack == 'backslash': item.filename = 'codex-path\\..\\host.exe'
                            if attack == 'case-alias': item.filename = item.filename.upper()
                            if attack == 'duplicate': item.filename = 'codex-command-runner.exe'
                            if attack in ('symlink', 'fifo'):
                                item.create_system = 3
                                item.external_attr = (ci.stat.S_IFLNK if attack == 'symlink' else ci.stat.S_IFIFO) << 16
                            if attack == 'directory-bit': item.external_attr |= 0x10
                        if item.filename == 'codex-package.json' and attack == 'manifest':
                            payload = b'{"entrypoint":"unexpected.exe"}'
                        import warnings
                        with warnings.catch_warnings():
                            warnings.simplefilter('ignore', UserWarning)
                            package.writestr(item, payload)
                payload = output.getvalue()
                # Keep download below its bound, but exceed the expanded aggregate.
                if attack == 'expanded-size':
                    packed = io.BytesIO()
                    with zipfile.ZipFile(io.BytesIO(valid)) as original, zipfile.ZipFile(packed, 'w', compression=zipfile.ZIP_DEFLATED) as package:
                        for item in original.infolist():
                            data = original.read(item)
                            if item.filename in ('codex-code-mode-host.exe', 'codex-command-runner.exe'): data = b'x' * 15000
                            package.writestr(item.filename, data)
                    payload = packed.getvalue()
                limit = max(len(payload) + 1, 20000) if attack == 'expanded-size' else ci.MAX_CODEX_BYTES
                with patch.object(ci, 'MAX_CODEX_BYTES', limit), \
                        patch.object(ci, 'MAX_TEAM_EXPANDED_CODEX_BYTES', limit), self.assertRaises(RuntimeError):
                    self.provision('win32', payload)
                self.assertEqual(self.version_checks, [])
                self.assertEqual(list(self.root.iterdir()), [])

    def test_bounded_download_and_corrupt_archive_never_execute(self):
        _, _, payload = self.archive("linux")
        with patch.object(ci, "MAX_CODEX_BYTES", 1), self.assertRaisesRegex(RuntimeError, "safety limit"):
            self.provision("linux", payload)
        with self.assertRaisesRegex(RuntimeError, "Invalid Codex archive"):
            self.provision("linux", b"not an archive")
        self.assertEqual(self.version_checks, [])
        self.assertEqual(list(self.root.iterdir()), [])

    def test_existing_destination_and_unsupported_host_never_download(self):
        self.destination.mkdir()
        marker = self.destination / "kept"
        marker.write_bytes(b"unrelated")
        with patch.object(ci.sys, "platform", "linux"), patch.object(ci.platform, "machine", return_value="x86_64"), \
             patch.object(ci, "urlopen") as fetch:
            with self.assertRaisesRegex(RuntimeError, "Refusing to overwrite"):
                ci.provision_codex(self.destination, profile=self.profile)
            self.assertEqual(marker.read_bytes(), b"unrelated")
            fetch.assert_not_called()
        with patch.object(ci.platform, "machine", return_value="arm64"), patch.object(ci, "urlopen") as fetch:
            with self.assertRaisesRegex(RuntimeError, "x64 Linux or Windows"):
                ci.provision_codex(self.root / "new", profile=self.profile)
            fetch.assert_not_called()


class CurrentTeamCodexProvisionTests(NativeCodexProvisionTests):
    # Run the same extraction/auth/failure contracts against both independent pins.
    profile = 'team'
    version = ci.TEAM_CODEX_VERSION
    assets = ci.TEAM_CODEX_ASSETS
    windows_members = ci.TEAM_WINDOWS_CODEX_MEMBERS
    windows_manifest = ci.TEAM_WINDOWS_CODEX_MANIFEST

    def test_exact_pins(self):
        self.assertEqual(ci.TEAM_CODEX_VERSION, '0.179.0')
        self.assertEqual(ci.TEAM_CODEX_ASSETS['linux'][1],
                         '8b465d21c85547983e2b4c789f5c05075b746fcff7cd67455b65481c78c93e74')
        self.assertEqual(ci.TEAM_CODEX_ASSETS['win32'][1],
                         'd82d17aad11c86801df9d00182335bd20e95e6dd412abeef5fde441387e2873d')
        self.assertEqual(set(ci.TEAM_WINDOWS_CODEX_MEMBERS) - set(ci.WINDOWS_CODEX_MEMBERS),
                         {'bin/codex-exec-server.exe'})
        self.assertTrue(set(ci.WINDOWS_CODEX_MEMBERS) < set(ci.TEAM_WINDOWS_CODEX_MEMBERS))
        self.assertEqual(ci.TEAM_WINDOWS_CODEX_MANIFEST, {
            **ci.WINDOWS_CODEX_MANIFEST, 'version': '0.179.0',
            'execServer': 'bin/codex-exec-server.exe',
        })

    def test_profiles_reject_each_others_windows_inventory(self):
        for source in (self, NativeCodexProvisionTests()):
            _, _, payload = source.archive('win32')
            archive = self.root / f'{source.profile}.zip'
            archive.write_bytes(payload)
            directory = self.root / source.profile
            directory.mkdir()
            target = 'relocation' if source.profile == 'team' else 'team'
            with self.assertRaisesRegex(RuntimeError, 'inventory'):
                ci.extract_windows_codex(archive, directory, profile=target)
            self.assertEqual(list(directory.iterdir()), [])

    def test_aggregate_boundaries_are_profile_specific_without_large_payloads(self):
        self.assertEqual(ci.MAX_CODEX_BYTES, 512 * 1024 * 1024)
        self.assertEqual(ci.MAX_TEAM_EXPANDED_CODEX_BYTES, 1024 * 1024 * 1024)
        class ReachedManifest(Exception):
            pass
        for profile in ('relocation', 'team'):
            inventory = ci.WINDOWS_CODEX_MEMBERS if profile == 'relocation' else self.windows_members
            limit = ci.MAX_CODEX_BYTES if profile == 'relocation' else ci.MAX_TEAM_EXPANDED_CODEX_BYTES
            for total in (ci.MAX_CODEX_BYTES, ci.MAX_CODEX_BYTES + 1,
                          ci.MAX_TEAM_EXPANDED_CODEX_BYTES, ci.MAX_TEAM_EXPANDED_CODEX_BYTES + 1):
                with self.subTest(profile=profile, total=total):
                    items = [zipfile.ZipInfo(name) for name in inventory]
                    for item in items:
                        item.file_size = 0 if item.is_dir() else 1
                    # Bounded members carry synthetic sizes; no data is allocated/read.
                    remaining = total - sum(item.file_size for item in items)
                    for item in (item for item in items if item.filename.endswith('.exe')):
                        extra = min(remaining, ci.MAX_CODEX_BYTES - item.file_size)
                        item.file_size += extra
                        remaining -= extra
                    self.assertEqual(remaining, 0)
                    package = Mock()
                    package.infolist.return_value = items
                    package.getinfo.return_value.file_size = 1
                    package.read.side_effect = ReachedManifest
                    with patch.object(ci.zipfile, 'ZipFile') as opening:
                        opening.return_value.__enter__.return_value = package
                        if total <= limit:
                            with self.assertRaises(ReachedManifest):
                                ci.extract_windows_codex(self.root / 'synthetic.zip', self.root, profile=profile)
                            package.read.assert_called_once_with('codex-package.json')
                        else:
                            with self.assertRaisesRegex(RuntimeError, 'expanded Codex size'):
                                ci.extract_windows_codex(self.root / 'synthetic.zip', self.root, profile=profile)
                            package.read.assert_not_called()
                        package.open.assert_not_called()

    def test_current_aggregate_does_not_relax_member_metadata_or_manifest_bounds(self):
        for attack in ('member-size', 'empty-file', 'directory-size', 'encrypted', 'manifest-size'):
            with self.subTest(attack=attack):
                items = [zipfile.ZipInfo(name) for name in self.windows_members]
                for item in items:
                    item.file_size = 0 if item.is_dir() else 1
                entry = next(item for item in items if item.filename == 'bin/codex-exec-server.exe')
                if attack == 'member-size': entry.file_size = ci.MAX_CODEX_BYTES + 1
                if attack == 'empty-file': entry.file_size = 0
                if attack == 'directory-size': items[0].file_size = 1
                if attack == 'encrypted': entry.flag_bits |= 1
                package = Mock()
                package.infolist.return_value = items
                package.getinfo.return_value.file_size = 4097 if attack == 'manifest-size' else 1
                with patch.object(ci.zipfile, 'ZipFile') as opening:
                    opening.return_value.__enter__.return_value = package
                    with self.assertRaisesRegex(RuntimeError, 'Unsafe|manifest size'):
                        ci.extract_windows_codex(self.root / 'synthetic.zip', self.root, profile='team')
                package.read.assert_not_called()
                package.open.assert_not_called()

    def test_unknown_profile_fails_before_download_and_default_stays_historical(self):
        with patch.object(ci, 'urlopen') as fetch:
            with self.assertRaisesRegex(ValueError, 'profile'):
                ci.provision_codex(self.destination, profile='typo')
            fetch.assert_not_called()
        with patch.object(ci.sys, 'platform', 'linux'), \
                patch.object(ci.platform, 'machine', return_value='x86_64'), \
                patch.object(ci, 'urlopen', side_effect=RuntimeError('stop before download')) as fetch:
            with self.assertRaisesRegex(RuntimeError, 'stop before download'):
                ci.provision_codex(self.destination)
            fetch.assert_called_once_with(
                'https://github.com/openai/codex/releases/download/rust-v0.161.0/'
                'codex-x86_64-unknown-linux-musl.tar.gz', timeout=60)


if __name__ == '__main__':
    unittest.main()
