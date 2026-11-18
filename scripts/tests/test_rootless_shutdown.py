import importlib.util
from pathlib import Path
import json
import unittest

spec = importlib.util.spec_from_file_location('drain', Path(__file__).resolve().parents[1] / 'drain-rootless-apps.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class ShutdownTests(unittest.TestCase):
    def test_only_active_quadlets_are_stopped(self):
        rows = [dict(unit=n, active=a) for n, a in [
            ('bitcoin-core.service', 'active'), ('lnd.service', 'activating'),
            ('removed.service', 'inactive'), ('dbus.service', 'active'),
            ('--bad.service', 'active')]]
        paths = {'bitcoin-core.service': '/home/a/.config/containers/systemd/bitcoin-core.container',
                 'lnd.service': '/home/a/.config/containers/systemd/lnd.container',
                 'dbus.service': '/usr/lib/systemd/user/dbus.service'}
        self.assertEqual(module.quadlet_units(rows, paths.__getitem__), ['bitcoin-core.service', 'lnd.service'])

    def test_managed_transaction_precedes_legacy_stop(self):
        calls = []
        def run(args, **kwargs):
            calls.append(args)
            if 'list-units' in args:
                return json.dumps([dict(unit=n, active='active') for n in ['bitcoin-core.service', 'lnd.service', 'podman-restart.service']])
            if 'Result' in args:
                return 'success'
            if 'show' in args:
                return '/units/app.container' if args[3] != 'podman-restart.service' else ''
            return ''
        module.drain(run)
        stops = [c for c in calls if 'stop' in c]
        self.assertEqual(stops, [['systemctl', '--user', 'stop', 'lnd.service'],
                                 ['systemctl', '--user', 'stop', 'bitcoin-core.service'],
                                 ['systemctl', '--user', 'stop', 'podman-restart.service']])
        self.assertFalse(any('start' in c or 'enable' in c or 'rm' in c for c in calls))

    def test_failed_stop_is_not_reported_as_success_or_forced(self):
        calls = []
        def run(args, **kwargs):
            calls.append(args)
            if 'list-units' in args:
                return json.dumps([dict(unit='bitcoin-core.service', active='active')])
            if 'show' in args:
                return '/units/core.container'
            raise RuntimeError('stop failed')
        with self.assertRaises(RuntimeError):
            module.drain(run)
        self.assertFalse(any('kill' in c or 'rm' in c for c in calls))

    def test_daemon_failure_is_not_hidden_by_successful_stop_job(self):
        def run(args, **kwargs):
            if 'list-units' in args:
                return json.dumps([dict(unit='lnd.service', active='active')])
            if 'SourcePath' in args:
                return '/units/lnd.container'
            if 'Result' in args:
                return 'exit-code'
            return ''
        with self.assertRaisesRegex(RuntimeError, 'lnd.service'):
            module.drain(run)

    def test_failed_quadlet_still_drains_legacy_before_reporting(self):
        for transaction_error in (False, True):
            calls = []
            def run(args, **kwargs):
                calls.append(args)
                if 'list-units' in args:
                    return json.dumps([dict(unit=n, active='active') for n in ['lnd.service', 'podman-restart.service']])
                if 'SourcePath' in args:
                    return '/units/lnd.container' if args[3] == 'lnd.service' else ''
                if 'Result' in args:
                    return 'exit-code'
                if transaction_error and args == ['systemctl', '--user', 'stop', 'lnd.service']:
                    raise RuntimeError('failed stop transaction')
                return ''
            with self.assertRaisesRegex(RuntimeError, 'lnd.service'):
                module.drain(run)
            self.assertIn(['systemctl', '--user', 'stop', 'podman-restart.service'], calls)
            self.assertIn(['systemctl', '--user', 'show', 'podman-restart.service', '-p', 'Result', '--value'], calls)

    def test_legacy_failed_result_is_reported(self):
        def run(args, **kwargs):
            if 'list-units' in args:
                return json.dumps([dict(unit='podman-restart.service', active='active')])
            return 'exit-code' if 'Result' in args else ''
        with self.assertRaisesRegex(RuntimeError, 'podman-restart.service'):
            module.drain(run)

    def test_wallet_providers_outlive_consumers_without_starting_missing_apps(self):
        self.assertEqual(module.stop_batches(['bitcoin-core.service', 'lnd.service', 'lnd-tor.service', 'archy-lnd-ui.service']),
                         [['lnd.service', 'archy-lnd-ui.service'], ['lnd-tor.service'], ['bitcoin-core.service']])
        self.assertEqual(module.stop_batches(['lnd.service']), [['lnd.service']])
        self.assertEqual(module.stop_batches([]), [])

    def test_only_known_running_legacy_cloud_is_drained(self):
        info = dict(Name='filebrowser', ImageName='source.archipelago-foundation.org/lfg2025/filebrowser:v2.63.23',
                    State=dict(Running=True), Config=dict(Labels={}),
                    Mounts=[dict(Type='bind', Destination=d, Source=s) for d, s in [
                        ('/srv', '/var/lib/archipelago/filebrowser'), ('/data', '/var/lib/archipelago/filebrowser-data')]])
        def exercise(current, listed=True):
            calls = []
            def run(args, **kwargs):
                calls.append(args)
                if args[1] == 'ps': return 'filebrowser' if listed else ''
                if args[1] == 'inspect': return json.dumps([current])
                return ''
            module.drain_legacy_filebrowser(run)
            return calls
        self.assertEqual(exercise(info)[-1], ['podman', 'stop', '--time=30', 'filebrowser'])
        self.assertEqual(len(exercise(info, listed=False)), 1)
        for changed in [dict(State=dict(Running=False)), dict(Config=dict(Labels={'PODMAN_SYSTEMD_UNIT': 'filebrowser.service'}))]:
            self.assertFalse(any(c[1] == 'stop' for c in exercise({**info, **changed})))
        for changed in [dict(ImageName='unrelated/custom:latest'), dict(Mounts=[]), dict(Name='custom')]:
            with self.assertRaises(RuntimeError):
                exercise({**info, **changed})

    def test_no_installed_apps_never_starts_or_stops_unrelated_services(self):
        calls = []
        def run(args, **kwargs):
            calls.append(args)
            return json.dumps([dict(unit='dbus.service', active='active')]) if 'list-units' in args else ''
        module.drain(run)
        self.assertFalse(any('stop' in c for c in calls))


if __name__ == '__main__':
    unittest.main()
