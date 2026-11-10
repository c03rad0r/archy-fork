// Runs inside the installed Immich server; only its own API key service writes.
// Uses an independent admin application context, never starts API workers.
const { createRequire } = require('node:module');
const localRequire = createRequire('/usr/src/app/server/package.json');
(async () => {
  let app;
  try {
    if (localRequire('./package.json').version !== '2.7.4') throw new Error('Unsupported version');
    const { CommandFactory } = localRequire('nest-commander');
    const { ImmichAdminModule } = localRequire('./dist/app.module.js');
    const { UserRepository } = localRequire('./dist/repositories/user.repository.js');
    const { ApiKeyService } = localRequire('./dist/services/api-key.service.js');
    app = await CommandFactory.createWithoutRunning(ImmichAdminModule, { logger: false, abortOnError: false });
    const users = (await app.get(UserRepository).getList()).filter(user => user.isAdmin && !user.deletedAt);
    if (users.length !== 1) throw new Error('Owner account setup required');
    const created = await app.get(ApiKeyService).create({ user: users[0] }, {
      name: 'Archipelago Cloud',
      permissions: ['user.read', 'asset.read', 'asset.view', 'asset.download', 'asset.upload', 'asset.delete', 'album.read'],
    });
    process.stdout.write(JSON.stringify({ kind: 'immich', key: created.secret }));
  } catch (_) {
    process.stderr.write('Cloud authorization unavailable\n');
    process.exitCode = 1;
    if (!app) process.exit(1);
  } finally {
    if (app) await app.close();
  }
})().catch(() => { process.exitCode = 1; });
