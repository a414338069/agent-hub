import { createBridge } from './lib/bridge.js'
import { defineTool as localDefineTool } from './lib/define-tool.js'
import { registerDshHostServiceInjection } from './lib/dsh-sessions.js'
import { registerSettingsApi } from './lib/settings-api.js'
import { registerHubTools } from './lib/tools.js'

export const inject = [
  'tools',
  'agents',
  'agentPresets',
  'sessionTitle',
  'tokenMeter',
  'sessionController',
]

/**
 * Host-only DSH 0.4.0-alpha.1 plugin entry.
 *
 * The real Host resolves `@deepseek-ai/dsh-tools` at apply time when possible;
 * a `link:`-installed plugin cannot see DSH's bundled packages from its own
 * directory, so the import falls back to the equivalent local helper. The
 * optional third argument is an embedding/test seam: tests can supply
 * `defineTool` (and a logger/clock/fetch implementation) without exposing
 * app.asar to Node.
 *
 * When the Host exposes the optional `connection` service, a small settings
 * page API is registered through `ctx.inject(['connection'], ...)`.
 * `connection` is intentionally not in the static `inject` list: a missing
 * service would leave the whole plugin pending forever.
 *
 * The same optional pattern binds the DSH runtime's `workspaceRegistry` (and
 * `sessions` when present) to the bridge's session service, so session
 * archiving/deletion can actually reach the native Host APIs.
 */
export async function apply(ctx, config = {}, runtime = {}) {
  const defineTool = await resolveDefineTool(runtime)
  const bridge = createBridge({ ctx, config, runtime })
  const disposeSettingsApi = registerSettingsApi({ ctx, bridge, runtime })
  const disposeHostServices = registerDshHostServiceInjection({ ctx, bridge, runtime })
  const toolDisposers = registerHubTools({ ctx, bridge, defineTool })
  let disposePluginGuard
  try {
    disposePluginGuard = ctx.tools?.guard?.(bridge.sessions.toolGuard)
  } catch (error) {
    bridge.logger?.warn?.(
      `agent-hub: plugin tools.guard registration failed (continuing without it): ${error?.message ?? error}`,
    )
  }
  let stopping
  const stop = () => {
    if (stopping) return stopping
    try {
      disposePluginGuard?.()
    } catch (error) {
      bridge.logger?.warn?.(
        `agent-hub: plugin tools.guard disposal failed: ${error?.message ?? error}`,
      )
    }
    try {
      bridge.sessions.releaseAllSessionHooks()
    } catch (error) {
      bridge.logger?.warn?.(
        `agent-hub: session hooks disposal failed: ${error?.message ?? error}`,
      )
    }
    for (const dispose of toolDisposers) {
      try {
        dispose()
      } catch {
        // Tool registration cleanup is best effort during plugin teardown.
      }
    }
    const settingsDisposed = Promise.resolve()
      .then(() => disposeSettingsApi())
      .catch((error) => {
        bridge.logger?.warn?.(
          `agent-hub: settings API disposal failed: ${error?.message ?? error}`,
        )
      })
    const hostServicesDisposed = Promise.resolve()
      .then(() => disposeHostServices())
      .catch((error) => {
        bridge.logger?.warn?.(
          `agent-hub: host service injection disposal failed: ${error?.message ?? error}`,
        )
      })
    stopping = Promise.allSettled([
      bridge.stop(),
      settingsDisposed,
      hostServicesDisposed,
    ]).then(() => undefined)
    return stopping
  }
  if (typeof ctx.effect === 'function') {
    ctx.effect(() => stop)
  } else if (typeof ctx.on === 'function') {
    const dispose = ctx.on('dispose', stop)
    if (typeof dispose === 'function') runtime.onDispose?.(dispose)
  }
  bridge.start()
  // Cordis treats a plugin's return value as an effect: it must be a disposer
  // function (or nullish). Returning the bridge object fails with
  // "Invalid effect" after the plugin has already started.
  return stop
}

async function resolveDefineTool(runtime) {
  if (typeof runtime.defineTool === 'function') return runtime.defineTool
  try {
    const module = await import('@deepseek-ai/dsh-tools')
    if (typeof module.defineTool === 'function') return module.defineTool
  } catch (error) {
    if (error?.code !== 'ERR_MODULE_NOT_FOUND') throw error
  }
  return localDefineTool
}

export { createBridge } from './lib/bridge.js'
