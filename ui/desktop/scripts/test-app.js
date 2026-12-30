const fs = require('fs');
const path = require('path');

const NAME = 'goose-test';

const entry = (main) => `const { app } = require('electron');
const fs = require('fs');
const path = require('path');

const root = path.join(app.getPath('appData'), '${NAME}', 'goose');
fs.mkdirSync(root, { recursive: true });
process.env.GOOSE_PATH_ROOT = root;
// The keychain entry and goose:// links belong to the installed Goose.
process.env.GOOSE_DISABLE_KEYRING = '1';
app.setAsDefaultProtocolClient = () => false;
app.whenReady().then(() => app.dock?.setBadge('TEST'));

require('./${main}');
`;

exports.makeTestApp = (config) => {
  // Vite builds these in. An update would replace this app with an official release.
  process.env.GOOSE_DISABLE_UPDATES = '1';
  process.env.GOOSE_BUNDLE_NAME = NAME;
  Object.assign(config.packagerConfig, {
    name: NAME,
    appBundleId: `com.electron.${NAME}`,
    protocols: [],
  });
  // Later than packageAfterCopy, where the Vite plugin writes package.json.
  config.hooks.packageAfterPrune = async (_config, buildPath) => {
    const file = path.join(buildPath, 'package.json');
    const manifest = JSON.parse(fs.readFileSync(file, 'utf8'));
    fs.writeFileSync(path.join(buildPath, `${NAME}.cjs`), entry(manifest.main));
    Object.assign(manifest, { name: NAME, productName: NAME, main: `${NAME}.cjs` });
    fs.writeFileSync(file, JSON.stringify(manifest, null, 2));
  };
};
