import { joinUrl } from './config.js'

function errorDetail(body) {
  if (typeof body === 'string' && body.trim() !== '') return body.trim()
  if (body && typeof body === 'object') {
    if (typeof body.error?.message === 'string') return body.error.message
    if (typeof body.error === 'string') return body.error
    if (typeof body.message === 'string') return body.message
    try {
      return JSON.stringify(body)
    } catch {
      return 'unserializable error body'
    }
  }
  return 'empty error body'
}

export class HubHttpError extends Error {
  constructor({ method, path, status, body }) {
    super(`${method} ${path} failed with HTTP ${status}: ${errorDetail(body)}`)
    this.name = 'HubHttpError'
    this.method = method
    this.path = path
    this.status = status
    this.body = body
  }
}

export class HubClient {
  constructor({ baseUrl, fetchImpl = globalThis.fetch }) {
    if (typeof fetchImpl !== 'function') {
      throw new TypeError('fetchImpl must be a function')
    }
    this.baseUrl = String(baseUrl).replace(/\/+$/, '')
    this.fetchImpl = fetchImpl
  }

  async request(method, path, { body, signal } = {}) {
    const headers = { accept: 'application/json' }
    const init = { method, headers, signal }
    if (body !== undefined) {
      headers['content-type'] = 'application/json'
      init.body = JSON.stringify(body)
    }
    let response
    try {
      response = await this.fetchImpl(joinUrl(this.baseUrl, path), init)
    } catch (error) {
      if (signal?.aborted) throw error
      const cause = error?.cause?.message ? ` (${error.cause.message})` : ''
      const wrapped = new Error(`${method} ${path} failed: ${error?.message ?? error}${cause}`, {
        cause: error,
      })
      wrapped.name = 'HubNetworkError'
      wrapped.method = method
      wrapped.path = path
      throw wrapped
    }
    const text = await response.text()
    let parsed = null
    if (text.trim() !== '') {
      try {
        parsed = JSON.parse(text)
      } catch (error) {
        if (!response.ok) {
          throw new HubHttpError({ method, path, status: response.status, body: text })
        }
        throw new Error(`${method} ${path} returned invalid JSON: ${error.message}`, { cause: error })
      }
    }
    if (!response.ok) {
      throw new HubHttpError({ method, path, status: response.status, body: parsed ?? text })
    }
    return parsed
  }

  get(path, options = {}) {
    return this.request('GET', path, options)
  }

  post(path, body, options = {}) {
    return this.request('POST', path, { ...options, body })
  }

  async getOptional(path, options = {}) {
    try {
      return await this.get(path, options)
    } catch (error) {
      if (error instanceof HubHttpError && error.status === 404) return null
      throw error
    }
  }
}
