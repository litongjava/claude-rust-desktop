import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import launch


class PresetTests(unittest.TestCase):
    def setUp(self):
        scratch = Path(__file__).resolve().parents[2] / 'temp'
        scratch.mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def put(self, path):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch()
        path.chmod(0o755)
        return path

    def layout(self, platform, root):
        bin_dir = root / 'cua_node/bin'
        ext = '.exe' if platform == 'win32' else ''
        cli = 'codex-cli/CodexCLI.app/Contents/MacOS/codex' if platform == 'darwin' else 'codex' + ext
        modules = bin_dir / 'node_modules' if ext else root / 'cua_node/lib/node_modules'
        modules.mkdir(parents=True)
        return launch.Runtime(self.put(bin_dir / ('node_repl' + ext)), self.put(bin_dir / ('node' + ext)),
                              modules, self.put(root / cli))

    def test_registered_windows_package_skips_removed_or_incomplete_versions(self):
        current = self.root / 'updated Store package'
        rt = self.layout('win32', current / 'app/resources')
        listed = subprocess.CompletedProcess([], 0, f'{self.root / "removed"}\n{current}\n')
        with patch.dict(os.environ, {'SystemRoot': str(self.root)}), patch('subprocess.run', return_value=listed):
            self.assertEqual(launch.runtime('win32'), rt)
            rt.node.unlink()
            with self.assertRaisesRegex(ValueError, 'bundled Node'):
                launch.runtime('win32')

    def test_mac_current_and_previous_bundle_names_and_native_paths(self):
        names = set(launch.resource_roots('darwin'))
        for name in ('ChatGPT.app', 'Codex.app'):
            self.assertIn(Path.home() / 'Applications' / name / 'Contents/Resources', names)
        app = self.root / 'Applications/ChatGPT.app/Contents/Resources'
        rt = self.layout('darwin', app)
        with patch.object(launch, 'resource_roots', return_value=[self.root / 'incomplete', app]):
            self.assertEqual(launch.runtime('darwin'), rt)
            flat = self.put(app / 'codex')
            rt.codex.unlink()
            self.assertEqual(launch.runtime('darwin').codex, flat)

    def test_linux_queries_the_native_desktop_package_for_each_distribution(self):
        root = self.root / 'package path/resources'
        for manager, package in [('dpkg-query', 'chatgpt'), ('rpm', 'chatgpt'), ('pacman', 'chatgpt-bin')]:
            with self.subTest(manager=manager), patch.object(Path, 'is_file', lambda p: p.name == manager):
                listed = subprocess.CompletedProcess([], 0, f'/bin/irrelevant\n{root.as_posix()}/app.asar\n')
                with patch('subprocess.run', return_value=listed) as run:
                    self.assertEqual(list(launch.resource_roots('linux')), [root])
                    self.assertEqual(run.call_args.args[0][-1], package)
                with patch('subprocess.run', return_value=subprocess.CompletedProcess([], 1, '')):
                    self.assertEqual(list(launch.resource_roots('linux')), [])

    def test_linux_requires_a_complete_runtime_and_never_configures_sky(self):
        root = self.root / 'resources'
        rt = self.layout('linux', root)
        with patch.object(launch, 'resource_roots', return_value=[root]):
            self.assertEqual(launch.runtime('linux'), rt)
            rt.repl.unlink()
            with self.assertRaisesRegex(ValueError, 'standalone CLI'):
                launch.runtime('linux')
        with patch.object(sys, 'platform', 'linux'), patch.object(sys, 'argv', ['launch', 'config', '--with-sky']):
            with self.assertRaisesRegex(ValueError, 'not supported in the Linux desktop preview'):
                launch.main()

    def test_opt_in_config_pins_only_the_launcher_and_requires_explicit_sky(self):
        rt = self.layout('darwin', self.root)
        with patch.object(launch, 'runtime', return_value=rt), patch.object(sys, 'platform', 'darwin'):
            for flags in ([], ['--with-sky']):
                with patch.object(sys, 'argv', ['launch', 'config', *flags]), contextlib.redirect_stdout(io.StringIO()) as out:
                    if flags:
                        with self.assertRaisesRegex(ValueError, 'does not contain @oai/sky'):
                            launch.main()
                        self.put(rt.modules / '@oai/sky/package.json')
                    self.assertEqual(launch.main(), 0)
                    self.assertEqual(json.loads(out.getvalue()), {'mcpServers': {'node_repl': {
                        'command': sys.executable, 'args': ['-I', str(Path(launch.__file__).resolve()), 'serve', *flags]}}})

    def test_env_preserves_profile_temp_and_sandbox_not_secrets_or_host_services(self):
        for platform in ('win32', 'darwin', 'linux'):
            rt = self.layout(platform, self.root / platform)
            self.put(rt.modules / '@oai/sky/package.json')
            parent = {'TEMP':'original', 'TMPDIR':'private-tmp', 'DEEPSEEK_CODE_MCP_INSTANCE':'owner',
                      'NODE_OPTIONS':'untrusted', 'BROWSER_USE_ACCESS_PIPE_PATH':'private', 'SKY_CUA_NATIVE_PIPE':'1',
                      'NODE_REPL_TRUSTED_SERVICES':'foreign', 'API_KEY':'private', 'CODEX_HOME':str(self.root)}
            with self.subTest(platform=platform), patch.object(sys, 'platform', platform), patch.dict(os.environ, parent, clear=True):
                env = launch.server_env(rt, False)
                self.assertEqual(json.loads(env['NODE_REPL_TRUSTED_SERVICES']), {})
                self.assertEqual(env['CODEX_CLI_PATH'], str(rt.codex))
                self.assertEqual(env['NODE_REPL_TRUSTED_CODE_PATHS'], str(rt.modules))
                self.assertFalse({'NODE_OPTIONS', 'API_KEY', 'SKY_CUA_NATIVE_PIPE', 'BROWSER_USE_ACCESS_PIPE_PATH'} & env.keys())
                if platform == 'win32':
                    self.assertEqual(env['TEMP'], 'original')
                else:
                    self.assertEqual((env['TMPDIR'], env['DEEPSEEK_CODE_MCP_INSTANCE']), ('private-tmp', 'owner'))
                if platform != 'linux':
                    self.assertEqual(json.loads(launch.server_env(rt, True)['NODE_REPL_TRUSTED_SERVICES']), {'sky':'@oai/sky/service'})

    def test_paths_reports_runtime_even_when_optional_references_are_inaccessible(self):
        rt = self.layout('win32', self.root / 'Store')
        for plugin in ('computer-use', 'browser'):
            (self.root / 'plugins/cache/openai-bundled' / plugin).mkdir(parents=True)
        with patch.object(launch, 'runtime', return_value=rt), patch.object(launch, 'codex_home', return_value=self.root), \
                patch.object(sys, 'platform', 'win32'), patch.object(sys, 'argv', ['launch', 'paths']), \
                patch.object(Path, 'iterdir', side_effect=PermissionError), \
                patch.object(Path, 'is_file', side_effect=PermissionError), contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(launch.main(), 0)
            self.assertEqual(json.loads(out.getvalue()), {'node_repl': str(rt.repl), 'sky_api': None,
                                                         'computer-use': None, 'browser': None})

    def test_plugin_paths_use_latest_complete_numeric_version_or_none(self):
        base = self.root / 'plugins/cache/openai-bundled/computer-use'
        files = ('docs/api.md', 'docs/confirmations.md')
        self.assertIsNone(launch.plugin_files(self.root, 'computer-use', files))
        for version in ('26.9', '26.10', 'latest'):
            for file in files:
                self.put(base / version / file)
        self.put(base / '26.11' / files[0])
        self.assertEqual(launch.plugin_files(self.root, 'computer-use', files), {f:str(base / '26.10' / f) for f in files})


if __name__ == '__main__':
    unittest.main()
