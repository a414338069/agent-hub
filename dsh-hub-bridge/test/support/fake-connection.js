/**
 * Test-only augmentation for the Fake Cordis `ctx` from `test-kit/fake-cordis.js`.
 *
 * It mirrors the two optional DSH Host contracts the settings API relies on:
 * `ctx.inject(deps, callback)` (the callback runs only once every requested
 * service exists) and the `connection` service with its exact Fetch-route
 * registry (`connection.fetch.register(route)` returning an async disposer and
 * rejecting duplicate paths). The core fake stays untouched so every other
 * test keeps exercising a Host without these optional services.
 */
export function installConnectionSupport(ctx) {
  const injectCalls = []
  const registeredRoutes = []
  ctx.injectCalls = injectCalls
  ctx.registeredRoutes = registeredRoutes
  ctx.connection = undefined
  ctx.inject = (deps, callback) => {
    const names = Array.isArray(deps) ? [...deps] : [deps]
    const record = { deps: names, called: false }
    injectCalls.push(record)
    const disposers = []
    let fiberDisposed = false
    const fiber = {
      async dispose() {
        if (fiberDisposed) return
        fiberDisposed = true
        for (const dispose of disposers.splice(0).reverse()) {
          try {
            await dispose()
          } catch {
            // Teardown is best effort in the fake.
          }
        }
      },
    }
    const available = names.every((name) => {
      try {
        return ctx[name] !== undefined
      } catch {
        return false
      }
    })
    if (!available) return fiber
    record.called = true
    // Mirror the real Cordis contract: the child context inherits the parent
    // and exposes only the services the callback asked for.
    const child = Object.create(ctx)
    for (const name of names) child[name] = ctx[name]
    const dispose = callback(child, {})
    if (typeof dispose === 'function') disposers.push(dispose)
    return fiber
  }

  ctx.enableConnection = () => {
    if (ctx.connection) return ctx.connection
    const routes = new Map()
    const connection = {
      routes,
      fetch: {
        register(route) {
          const path = route?.path
          if (typeof path !== 'string' || path === '') {
            throw new TypeError('connection.fetch.register requires a non-empty path')
          }
          if (routes.has(path)) {
            throw new Error(`route already registered: ${path}`)
          }
          routes.set(path, route)
          registeredRoutes.push(route)
          ctx.calls.push({ service: 'connection', method: 'register', path })
          return async () => {
            if (routes.get(path) === route) routes.delete(path)
          }
        },
      },
      async handle(request) {
        const pathname = new URL(request.url).pathname
        const route = routes.get(pathname)
        if (!route) {
          return new Response(JSON.stringify({ error: { message: `not found: ${pathname}` } }), {
            status: 404,
            headers: { 'content-type': 'application/json; charset=utf-8' },
          })
        }
        if (Array.isArray(route.methods) && !route.methods.includes(request.method)) {
          return new Response(JSON.stringify({ error: { message: 'method not allowed' } }), {
            status: 405,
            headers: { 'content-type': 'application/json; charset=utf-8' },
          })
        }
        return route.fetch(request)
      },
    }
    ctx.connection = connection
    return connection
  }
  return ctx
}
