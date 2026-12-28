// Local stand-in for DSH's `@deepseek-ai/dsh-tools` defineTool helper.
//
// A `link:`-installed plugin is loaded from its real repository directory, so
// Node resolves bare specifiers from there and never sees packages bundled
// inside DSH's app.asar. The bridge only needs defineTool to compile its small
// parameter shorthand into JSON Schema and validate call arguments, which this
// module does without depending on the DSH installation.

const ANNOTATIONS = ['title', 'description', 'default', 'examples']

function compilePropertyMap(spec = {}) {
  const properties = {}
  const required = []
  for (const [name, property] of Object.entries(spec)) {
    if (!property || typeof property !== 'object') {
      properties[name] = {}
      continue
    }
    const { required: isRequired, ...rest } = property
    if (isRequired === true) required.push(name)
    properties[name] = compileValueSchema(rest)
  }
  return { properties, ...(required.length > 0 ? { required } : {}) }
}

function compileValueSchema(spec) {
  const schema = {}
  if (!spec || typeof spec !== 'object') return schema
  for (const key of ANNOTATIONS) {
    if (Object.hasOwn(spec, key)) schema[key] = spec[key]
  }
  if (Array.isArray(spec.oneOf)) {
    schema.oneOf = spec.oneOf.map(compileValueSchema)
    return schema
  }
  if (spec.type === 'json') return schema
  if (spec.type) schema.type = spec.type
  if (spec.type === 'object' && spec.properties) {
    const { properties, required } = compilePropertyMap(spec.properties)
    schema.properties = properties
    if (required) schema.required = required
  }
  if (spec.type === 'array' && spec.items) schema.items = compileValueSchema(spec.items)
  if (Array.isArray(spec.enum)) schema.enum = [...spec.enum]
  if (Object.hasOwn(spec, 'const')) schema.const = spec.const
  return schema
}

/** Compile the per-property parameter shorthand into an open object schema. */
export function compileParameters(spec = {}) {
  const { properties, required } = compilePropertyMap(spec)
  return { type: 'object', properties, ...(required ? { required } : {}) }
}

function typeMatches(type, value) {
  switch (type) {
    case 'object':
      return value !== null && typeof value === 'object' && !Array.isArray(value)
    case 'array':
      return Array.isArray(value)
    case 'string':
      return typeof value === 'string'
    case 'number':
      return typeof value === 'number' && Number.isFinite(value)
    case 'integer':
      return Number.isInteger(value)
    case 'boolean':
      return typeof value === 'boolean'
    case 'null':
      return value === null
    default:
      return true
  }
}

/** Return path-qualified argument violations (empty means valid). */
export function validateArguments(schema, value, path = 'arguments') {
  const violations = []
  if (!schema || typeof schema !== 'object') return violations
  if (schema.type && !typeMatches(schema.type, value)) {
    violations.push(`${path}: expected ${schema.type}`)
    return violations
  }
  if (Array.isArray(schema.enum) && !schema.enum.includes(value)) {
    violations.push(`${path}: must be one of ${schema.enum.join(', ')}`)
  }
  if (schema.type === 'object' && value !== null && typeof value === 'object') {
    for (const key of schema.required ?? []) {
      if (!Object.hasOwn(value, key)) violations.push(`${path}.${key}: required`)
    }
    if (schema.properties) {
      for (const [key, property] of Object.entries(schema.properties)) {
        if (Object.hasOwn(value, key) && value[key] !== undefined) {
          violations.push(...validateArguments(property, value[key], `${path}.${key}`))
        }
      }
    }
  }
  if (schema.type === 'array' && Array.isArray(value) && schema.items) {
    value.forEach((item, index) => {
      violations.push(...validateArguments(schema.items, item, `${path}[${index}]`))
    })
  }
  return violations
}

/**
 * Build a registry-ready ToolDefinition from the same options shape used by
 * `@deepseek-ai/dsh-tools` defineTool.
 */
export function defineTool(options) {
  if (
    options.timeoutMs !== undefined &&
    (!Number.isFinite(options.timeoutMs) || options.timeoutMs <= 0)
  ) {
    throw new Error(`defineTool(${options.name}): timeoutMs must be a positive finite number`)
  }
  const parameters = compileParameters(options.parameters)
  return {
    name: options.name,
    description: options.description,
    parameters,
    output: {
      schema: options.output.schema,
      render: options.output.render,
      ...(options.output.presentationMeta !== undefined
        ? { presentationMeta: options.output.presentationMeta }
        : {}),
    },
    async execute(args, exec) {
      const violations = validateArguments(parameters, args)
      if (violations.length > 0) {
        const error = new Error(`invalid arguments: ${violations.join('; ')}`)
        error.name = 'ToolArgsError'
        error.code = 'INVALID_ARGS'
        throw error
      }
      return options.execute(args, exec)
    },
  }
}
