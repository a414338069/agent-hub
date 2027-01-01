// `node --test dsh-hub-bridge/test` (work-package verify_cmd) resolves a
// directory argument through package.json "main". Node v24 no longer expands a
// directory into its test files, so this dotfile aggregator loads every test
// file; dotfiles are skipped by default `node --test` discovery, which avoids
// executing the suite twice.
import './autonomous-guard.test.js'
import './claim-session.test.js'
import './client-settings.test.js'
import './dogfood.test.js'
import './hot-config.test.js'
import './model-selection.test.js'
import './reliability-v04.test.js'
import './rework.test.js'
import './rotation.test.js'
import './settings-api.test.js'
import './sse.test.js'
import './tools.test.js'
import './upg04.test.js'
import './usage.test.js'
import './watchdog.test.js'
