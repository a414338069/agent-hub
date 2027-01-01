// Directory-argument shim for `node --test claude-hub-bridge/test`; see
// dsh-hub-bridge/test/.run-all.js for why Node v24 needs it.
import './lib.test.mjs'
import './worker-managed.test.mjs'
import './worker.test.mjs'
