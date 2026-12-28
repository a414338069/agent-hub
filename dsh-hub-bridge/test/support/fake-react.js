const Fragment = Symbol.for('fake-react.fragment')

function flattenChildren(value, out = []) {
  if (Array.isArray(value)) {
    for (const child of value) flattenChildren(child, out)
  } else if (
    value !== null &&
    value !== undefined &&
    value !== false &&
    value !== true
  ) {
    out.push(value)
  }
  return out
}

function isThenable(value) {
  return value !== null && (typeof value === 'object' || typeof value === 'function') &&
    typeof value.then === 'function'
}

function depsEqual(previous, next) {
  if (!Array.isArray(previous) || !Array.isArray(next)) return false
  if (previous.length !== next.length) return false
  for (let index = 0; index < previous.length; index += 1) {
    if (!Object.is(previous[index], next[index])) return false
  }
  return true
}

function matches(predicate, node) {
  if (typeof predicate === 'function') return Boolean(predicate(node))
  return node !== null && node !== undefined && node.type === predicate
}

function walk(node, visit) {
  if (node === null || node === undefined) return
  visit(node)
  if (typeof node === 'object' && node.props) {
    const children = node.props.children
    if (Array.isArray(children)) {
      for (const child of children) walk(child, visit)
    } else {
      walk(children, visit)
    }
  }
}

function findInTree(tree, predicate) {
  let found = null
  walk(tree, (node) => {
    if (found === null && matches(predicate, node)) found = node
  })
  return found
}

function findAllInTree(tree, predicate) {
  const results = []
  walk(tree, (node) => {
    if (matches(predicate, node)) results.push(node)
  })
  return results
}

function textContent(node) {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(textContent).join('')
  if (node !== null && typeof node === 'object' && node.props) {
    const children = node.props.children
    if (Array.isArray(children)) return children.map(textContent).join('')
    return textContent(children)
  }
  return ''
}

function createEvent(target) {
  return {
    target,
    currentTarget: target,
    preventDefault() {},
    stopPropagation() {},
  }
}

export function createFakeReact() {
  let activeRuntime = null

  function currentRuntime() {
    if (!activeRuntime) throw new Error('hooks can only be called while rendering')
    return activeRuntime
  }

  function useHook(type, create) {
    const runtime = currentRuntime()
    const index = runtime.currentIndex
    runtime.currentIndex += 1
    let hook = runtime.hooks[index]
    if (!hook) {
      hook = create()
      hook.type = type
      runtime.hooks[index] = hook
    } else if (hook.type !== type) {
      throw new Error(`hook order changed at index ${index}: expected ${hook.type}, got ${type}`)
    }
    return hook
  }

  function useState(initial) {
    const runtime = currentRuntime()
    const hook = useHook('state', () => {
      const slot = { value: typeof initial === 'function' ? initial() : initial }
      // Setters read the latest slot value so repeated updates before a render compose.
      slot.set = (action) => {
        const next = typeof action === 'function' ? action(slot.value) : action
        if (Object.is(next, slot.value)) return
        slot.value = next
        runtime.pending = true
      }
      return slot
    })
    return [hook.value, hook.set]
  }

  function useRef(initial) {
    const hook = useHook('ref', () => ({ ref: { current: initial } }))
    return hook.ref
  }

  function useMemo(factory, deps) {
    const hook = useHook('memo', () => ({ value: undefined, deps: undefined, initialized: false }))
    if (!hook.initialized || deps === undefined || !depsEqual(hook.deps, deps)) {
      hook.value = factory()
      hook.deps = deps
      hook.initialized = true
    }
    return hook.value
  }

  function useCallback(callback, deps) {
    const hook = useHook('callback', () => ({
      callback: undefined,
      deps: undefined,
      initialized: false,
    }))
    if (!hook.initialized || deps === undefined || !depsEqual(hook.deps, deps)) {
      hook.callback = callback
      hook.deps = deps
      hook.initialized = true
    }
    return hook.callback
  }

  function useEffect(effect, deps) {
    const runtime = currentRuntime()
    const hook = useHook('effect', () => ({ deps: undefined, initialized: false, cleanup: null }))
    runtime.renderEffects.push({ hook, effect, deps })
  }

  const React = {
    Fragment,
    createElement(type, props, ...children) {
      return {
        type,
        props: {
          ...(props ?? {}),
          children: flattenChildren(children),
        },
      }
    },
    useState,
    useEffect,
    useMemo,
    useCallback,
    useRef,
  }

  function renderOnce(runtime) {
    runtime.currentIndex = 0
    runtime.renderEffects = []
    const previous = activeRuntime
    activeRuntime = runtime
    let tree
    try {
      tree = runtime.Component(runtime.props)
    } finally {
      activeRuntime = previous
    }
    if (Array.isArray(tree)) {
      tree = { type: Fragment, props: { children: flattenChildren(tree) } }
    }
    runtime.tree = tree
  }

  async function runEffects(runtime) {
    const records = runtime.renderEffects
    runtime.renderEffects = []
    for (const record of records) {
      const { hook, effect, deps } = record
      if (hook.initialized && deps !== undefined && depsEqual(hook.deps, deps)) continue
      if (typeof hook.cleanup === 'function') {
        const cleanupResult = hook.cleanup()
        if (isThenable(cleanupResult)) await cleanupResult
        hook.cleanup = null
      }
      hook.deps = deps
      hook.initialized = true
      const result = effect()
      if (typeof result === 'function') {
        hook.cleanup = result
      } else if (isThenable(result)) {
        await result
      }
    }
  }

  // Let async effects started without returning a promise settle before checking state updates.
  async function settle() {
    for (let index = 0; index < 20; index += 1) await Promise.resolve()
    await new Promise((resolve) => setTimeout(resolve, 0))
    for (let index = 0; index < 20; index += 1) await Promise.resolve()
  }

  async function runRenderLoop(runtime, { force = false } = {}) {
    let mustRender = force
    for (let pass = 0; pass < 100; pass += 1) {
      if (!mustRender) {
        await settle()
        mustRender = runtime.pending
      }
      if (!mustRender) break
      mustRender = false
      runtime.pending = false
      renderOnce(runtime)
      await runEffects(runtime)
      await settle()
      mustRender = runtime.pending
    }
    if (runtime.pending) throw new Error('fake-react render loop exceeded 100 passes')
  }

  function makeView(runtime) {
    return {
      get root() {
        return runtime.tree
      },
      get element() {
        return runtime.tree
      },
      get tree() {
        return runtime.tree
      },
      find(predicate) {
        return findInTree(runtime.tree, predicate)
      },
      findAll(predicate) {
        return findAllInTree(runtime.tree, predicate)
      },
      text(node = runtime.tree) {
        return textContent(node)
      },
      textContent(node = runtime.tree) {
        return textContent(node)
      },
      async rerender() {
        await runRenderLoop(runtime, { force: true })
      },
      async flush() {
        await runRenderLoop(runtime)
      },
      async click(node) {
        const handler = node?.props?.onClick
        if (typeof handler !== 'function') throw new Error('click target has no onClick handler')
        const result = handler(createEvent(node))
        if (isThenable(result)) await result
        await runRenderLoop(runtime)
      },
      async change(node, value) {
        if (!node || !node.props) throw new Error('change target is not an element')
        node.props.value = value
        const handler = node.props.onChange
        if (typeof handler !== 'function') throw new Error('change target has no onChange handler')
        const target = { ...node, value }
        const result = handler(createEvent(target))
        if (isThenable(result)) await result
        await runRenderLoop(runtime)
      },
      async unmount() {
        for (const hook of runtime.hooks) {
          if (hook?.type === 'effect' && typeof hook.cleanup === 'function') {
            const result = hook.cleanup()
            if (isThenable(result)) await result
            hook.cleanup = null
          }
        }
        runtime.tree = null
      },
    }
  }

  async function mount(Component, props = {}) {
    const runtime = {
      Component,
      props,
      hooks: [],
      currentIndex: 0,
      renderEffects: [],
      pending: false,
      tree: null,
    }
    await runRenderLoop(runtime, { force: true })
    return makeView(runtime)
  }

  return { React, mount }
}
