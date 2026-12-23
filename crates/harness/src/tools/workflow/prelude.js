// Runs before a script and gives it its functions. Evaluates to a function that the harness calls once.
((start, note, end, args) => {
  const text = v => String(v).toWellFormed()
  const why = e => {
    // The engine throws this when it has no room left even for the error.
    if (e === null) return 'it threw null, which happens when a script needs more than 64 MB'
    try {
      const line = /script:(\d+)/.exec(e?.stack)
      return text(e) + (line ? ` (line ${line[1]})` : '')
    } catch {
      return 'something that has no text was thrown'
    }
  }
  const need = (ok, what) => {
    if (!ok) throw new TypeError(what)
  }

  const waiting = new Map()
  const agent = async (prompt, options = {}) => {
    need(typeof prompt === 'string' && prompt.trim(), 'agent needs a prompt that is a text and not empty')
    // `null` counts as not given, as elsewhere.
    const { label: name, schema: shape, agentType: kind, ...rest } = options ?? {}
    const [label, schema, agentType] = [name ?? '', shape ?? undefined, kind ?? undefined]
    need(!Object.keys(rest).length, `agent has no option ${Object.keys(rest)}. Its options are label, schema and agentType`)
    const isObject = typeof schema === 'object' && schema && (schema.type ?? 'object') === 'object'
    need(schema === undefined || isObject, 'the schema of agent must be a JSON Schema of an object')
    const id = start(text(prompt), text(label), schema && text(JSON.stringify(schema)), agentType === undefined ? undefined : text(agentType))
    const result = await new Promise((yes, no) => waiting.set(id, [yes, no]))
    if (result === null) note(`Agent ${label || id} gave no object that fits the schema, so its result is null.`, false)
    return result
  }

  const orNull = async (where, f) => {
    try {
      return await f()
    } catch (e) {
      note(`A function in ${where} failed, so its result is null: ${why(e)}`, true)
      return null
    }
  }
  const parallel = async list => {
    const fine = Array.isArray(list) && list.every(f => typeof f === 'function')
    need(fine, 'parallel needs a list of functions, such as [() => agent("one"), () => agent("two")]')
    return Promise.all(list.map(f => orNull('parallel', f)))
  }
  const pipeline = async (items, ...stages) => {
    need(Array.isArray(items), 'the first argument of pipeline must be a list')
    need(stages.every(f => typeof f === 'function'), 'the stages of pipeline must be functions')
    const through = (item, index) => async () => {
      let value = item
      for (const stage of stages) value = await stage(value, item, index)
      return value
    }
    return Promise.all(items.map((item, index) => orNull('pipeline', through(item, index))))
  }

  const none = what => {
    throw new Error(`${what} is not available in a script. Pass such a value in args`)
  }
  const RealDate = Date
  const SafeDate = new Proxy(RealDate, {
    construct: (t, a, n) => (a.length ? Reflect.construct(t, a, n) : none('The current time')),
    apply: () => none('The current time'),
  })
  RealDate.now = () => none('Date.now')
  RealDate.prototype.constructor = SafeDate
  Math.random = () => none('Math.random')
  // A proxy could give a list any length.
  delete globalThis.Proxy

  // The functions of lists go through every place without looking at the clock, and a thing that only has a length
  // needs no memory. So they take real lists of a limited size. What they need here is kept from the script.
  const MOST = 1e7
  const { isArray } = Array
  const { apply } = Reflect
  const object = Object
  const spreadable = Symbol.isConcatSpreadable
  // The places of a list and of the lists in it that are opened up too.
  const places = (list, depth) => {
    let n = list.length
    for (let i = 0; depth > 0 && n <= MOST && i < list.length; i++) {
      if (isArray(list[i])) n += places(list[i], depth - 1)
    }
    return n
  }
  const sizes = {
    __proto__: null,
    flat: (list, a) => places(list, a.length ? a[0] : 1),
    concat: (list, more) => {
      let n = list.length
      for (let i = 0; i < more.length; i++) {
        if (isArray(more[i])) n += more[i].length
        else if (object(more[i]) === more[i] && spreadable in more[i]) return Infinity
      }
      return n
    },
  }
  for (const name of Object.getOwnPropertyNames(Array.prototype)) {
    const real = Array.prototype[name]
    if (name === 'constructor' || typeof real !== 'function') continue
    const long = `the list is too long for ${name}, or is no list`
    const checked = {
      [name](...a) {
        need(isArray(this), long)
        // Read once, so that it can't be another number for the real function.
        if (name === 'flat' && a.length) a[0] = a[0] === undefined ? 1 : +a[0]
        need((sizes[name] ? sizes[name](this, a) : this.length) <= MOST, long)
        if (name === 'flatMap' && typeof a[0] === 'function') {
          const f = a[0]
          const self = a[1]
          let n = 0
          a[0] = (value, index, list) => {
            const made = apply(f, self, [value, index, list])
            if (isArray(made)) need((n += made.length) <= MOST, long)
            return made
          }
        }
        return apply(real, this, a)
      },
    }
    Object.defineProperty(Array.prototype, name, { value: checked[name] })
  }

  Object.assign(globalThis, {
    Date: SafeDate,
    agent,
    parallel,
    pipeline,
    phase: title => note(`== ${text(title)}`, false),
    log: line => note(text(line), false),
    args: args === undefined ? undefined : JSON.parse(args),
  })

  const show = v => (typeof v === 'string' ? v : v === undefined ? '' : JSON.stringify(v) ?? '')
  return {
    settle(id, ok, value) {
      const [yes, no] = waiting.get(id)
      waiting.delete(id)
      if (ok) yes(JSON.parse(value))
      else no(new Error(value))
    },
    watch(script) {
      script.then(v => end(true, text(show(v)))).catch(e => end(false, why(e)))
    },
    // Settles once every job that is queued now has run.
    async round() {
      await null
    },
  }
})
