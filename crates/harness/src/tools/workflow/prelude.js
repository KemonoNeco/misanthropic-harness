// Runs before a script and gives it its functions. Evaluates to a function that the harness calls once.
((kind, start, note, end, args, check) => {
  'use strict'
  // What the functions here need is kept, since a script can change the built-ins.
  const RealString = String
  const { isArray } = Array
  const { apply, construct } = Reflect
  const object = Object
  const { defineProperty: define, getOwnPropertyDescriptor: described, getOwnPropertyNames, getPrototypeOf } = Object
  const { parse, stringify, isRawJSON } = JSON
  const { toWellFormed, includes } = String.prototype
  const { then } = Promise.prototype
  const { exec } = RegExp.prototype
  const text = v => apply(toWellFormed, RealString(v), [])
  const why = e => {
    // The engine throws this when it has no room left even for the error.
    if (e === null) return 'it threw null, which happens when a script needs more than 64 MB'
    try {
      const line = apply(exec, /script:(\d+)/, [e?.stack])
      return text(e) + (line ? ` (line ${line[1]})` : '')
    } catch {
      return 'something that has no text was thrown'
    }
  }
  const need = (ok, what) => {
    if (!ok) throw new TypeError(what)
  }

  const waiting = { __proto__: null }
  const agent = async (prompt, options = {}) => {
    need(typeof prompt === 'string' && prompt.trim(), 'agent needs a prompt that is a text and not empty')
    // `null` counts as not given, as elsewhere.
    const { label: name, schema: shape, agentType: kind, ...rest } = options ?? {}
    const [label, schema, agentType] = [name ?? '', shape ?? undefined, kind ?? undefined]
    need(!Object.keys(rest).length, `agent has no option ${Object.keys(rest)}. Its options are label, schema and agentType`)
    const isObject = typeof schema === 'object' && schema && (schema.type ?? 'object') === 'object'
    need(schema === undefined || isObject, 'the schema of agent must be a JSON Schema of an object')
    const id = start(text(prompt), text(label), schema && text(safeStringify(schema)), agentType === undefined ? undefined : text(agentType))
    const result = await new Promise((yes, no) => (waiting[id] = [yes, no]))
    if (result === null) note(`Agent ${label || id} gave no object that fits the schema, so its result is null.`, false)
    return result
  }

  // For a script that calls tools instead.
  const call = async (tool, input = {}) => {
    need(typeof tool === 'string' && tool, "call needs the name of a tool first, such as call('Read', {file_path: 'a.txt'})")
    need(typeof input === 'object' && input && !isArray(input), 'the second argument of call must be an object with the arguments of the tool')
    const id = start(text(tool), text(safeStringify(input)))
    return new Promise((yes, no) => (waiting[id] = [yes, no]))
  }
  const RealPromise = Promise
  const print = (...values) => {
    let line = ''
    for (let i = 0; i < values.length; i++) {
      need(!(values[i] instanceof RealPromise), 'print got a call that is still at work. Write print(await call(...))')
      line += (i ? ' ' : '') + show(values[i])
    }
    note(text(line), false)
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
  const RealProxy = Proxy
  // No prototype, so that a script can't add traps, which would be handed the real thing.
  const SafeDate = new RealProxy(RealDate, {
    __proto__: null,
    construct: (t, a, n) => (a.length ? (check(), construct(t, a, n)) : none('The current time')),
    apply: () => none('The current time'),
  })
  RealDate.now = () => none('Date.now')
  RealDate.prototype.constructor = SafeDate
  Math.random = () => none('Math.random')
  // A proxy could give a list any length.
  delete globalThis.Proxy

  // The clock only stops a script where the engine looks at it. It does that now and then in the script's own code, but
  // not inside most built-in functions. So those that can take long look at it first, or are limited.
  const swap = (of, name, value) => define(of, name, { value })
  const timed = (of, names = getOwnPropertyNames(of)) => {
    for (let i = 0; i < names.length; i++) {
      const name = names[i]
      const real = described(of, name).value
      if (name === 'constructor' || typeof real !== 'function') continue
      const checked = {
        [name](...a) {
          check()
          return apply(real, this, a)
        },
      }
      swap(of, name, checked[name])
    }
  }

  // The functions of lists go through every place, and a thing that only has a length needs no memory. So they take
  // real lists of a limited size.
  const MOST = 1e7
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
  timed(Array.prototype)
  const listed = getOwnPropertyNames(Array.prototype)
  for (let i = 0; i < listed.length; i++) {
    const name = listed[i]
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
    swap(Array.prototype, name, checked[name])
  }
  // Some built-ins take the places of a list from its iterator without any call, also for a thing that only has a
  // length. With a function of the script around each step, the engine looks at the clock.
  const steps = getPrototypeOf([][Symbol.iterator]())
  const { next } = steps
  swap(steps, 'next', { next() { return apply(next, this, []) } }.next)

  timed(Array, ['from', 'of'])
  timed(object)
  timed(JSON, ['parse'])
  timed(String.prototype)
  timed(Set.prototype)
  timed(BigInt.prototype)
  timed(RegExp, ['escape'])
  timed(RegExp.prototype, ['exec', 'test'])
  timed(RealDate, ['parse'])
  timed(Reflect, ['ownKeys'])
  const uris = ['encodeURI', 'encodeURIComponent', 'decodeURI', 'decodeURIComponent', 'escape', 'unescape']
  timed(globalThis, ['parseInt', 'parseFloat', ...uris])

  // Some take far longer than the text is long. Each argument is turned into a text once, here, so that the real
  // function gets what was measured. A template would not do: it calls a function that a script can change.
  const isObject = v => (typeof v === 'object' && v !== null) || typeof v === 'function'
  const method = (value, symbol) => (isObject(value) ? value[symbol] : undefined)
  const { match: MATCH, matchAll: MATCH_ALL, replace: REPLACE, search: SEARCH, split: SPLIT } = Symbol
  const given = v => need(v !== undefined && v !== null, 'a function of texts needs a text')
  // A search can compare the whole of what it looks for at every place.
  const searched = (s, what) => {
    need((s.length - what.length + 1) * what.length <= 1e9, 'the texts are too long to search one for the other')
  }
  const global = value => {
    if (value[MATCH]) need(apply(includes, RealString(value.flags), ['g']), "the regular expression needs the flag g")
  }
  const texts = ['indexOf', 'lastIndexOf', 'includes']
  for (let i = 0; i < texts.length; i++) {
    const name = texts[i]
    const real = String.prototype[name]
    const checked = {
      [name](...a) {
        given(this)
        const s = RealString(this)
        need(name !== 'includes' || !(isObject(a[0]) && a[0][MATCH]), 'includes takes no regular expression')
        a[0] = RealString(a[0])
        searched(s, a[0])
        return apply(real, s, a)
      },
    }
    swap(String.prototype, name, checked[name])
  }
  const { split, replace, replaceAll, match, matchAll, search, normalize, localeCompare } = String.prototype
  swap(String.prototype, 'split', {
    split(by, limit) {
      given(this)
      const own = method(by, SPLIT)
      if (own !== undefined && own !== null) return apply(own, by, [this, limit])
      const s = RealString(this)
      const what = by === undefined ? by : RealString(by)
      if (what !== undefined) searched(s, what)
      return apply(split, s, [what, limit])
    },
  }.split)
  // Every match costs much when the result gets too large, since the engine then goes on to the end.
  const MATCHES = 4e6
  const replacing = (name, real, all) => {
    const checked = {
      [name](what, by) {
        given(this)
        if (all && isObject(what)) global(what)
        const own = method(what, REPLACE)
        if (own !== undefined && own !== null) return apply(own, what, [this, by])
        const s = RealString(this)
        const found = RealString(what)
        need(!all || typeof by === 'function' || s.length <= MATCHES, `the text is too long for ${name}`)
        searched(s, found)
        return apply(real, s, [found, by])
      },
    }
    swap(String.prototype, name, checked[name])
  }
  replacing('replace', replace, false)
  replacing('replaceAll', replaceAll, true)

  // Compiling a regular expression takes far longer than its length for some, such as many alternatives.
  const PATTERN = 1e5
  const pattern = v => {
    const s = v === undefined ? v : RealString(v)
    need(s === undefined || s.length <= PATTERN, 'the pattern of a regular expression is too long')
    return s
  }
  const matching = (name, real, symbol) => {
    const checked = {
      [name](what) {
        given(this)
        if (name === 'matchAll' && isObject(what)) global(what)
        const own = method(what, symbol)
        if (own !== undefined && own !== null) return apply(own, what, [this])
        return apply(real, RealString(this), [pattern(what)])
      },
    }
    swap(String.prototype, name, checked[name])
  }
  matching('match', match, MATCH)
  matching('matchAll', matchAll, MATCH_ALL)
  matching('search', search, SEARCH)

  const RealRegExp = RegExp
  const expression = RealRegExp.prototype
  const source = described(expression, 'source').get
  const isExpression = v => {
    if (!isObject(v) || v === expression) return false
    try {
      apply(source, v, [])
      return true
    } catch {
      return false
    }
  }
  // What the constructor is to get: a real expression as it is, which was compiled before, or else short texts.
  const parts = (what, flags) => {
    if (isExpression(what)) return [what, flags]
    if (!(isObject(what) && what[MATCH])) return [pattern(what), flags]
    return [pattern(what.source), flags === undefined ? what.flags : flags]
  }
  const SafeRegExp = new RealProxy(RealRegExp, {
    __proto__: null,
    construct: (t, a, n) => construct(t, parts(a[0], a[1]), n),
    apply: (t, self, a) => {
      const [what, flags] = [a[0], a[1]]
      if (flags === undefined && isObject(what) && what[MATCH] && what.constructor === SafeRegExp) return what
      const made = parts(what, flags)
      return construct(t, made, t)
    },
  })
  swap(expression, 'constructor', SafeRegExp)
  delete expression.compile
  // These two make a new expression from the one they are called on, which must be real: of anything else, the engine
  // would compile the text.
  const copying = [SPLIT, MATCH_ALL]
  for (let i = 0; i < copying.length; i++) {
    const real = expression[copying[i]]
    swap(expression, copying[i], {
      copy(...a) {
        need(isExpression(this), 'this needs a regular expression')
        return apply(real, this, a)
      },
    }.copy)
  }

  // Putting marks such as accents in order takes the square of how many follow each other.
  const marks = /(?<![\p{M}\uff9e\uff9f])[\p{M}\uff9e\uff9f]{100}/u
  const ordered = v => {
    const s = RealString(v)
    need(s.length <= 1000 || apply(exec, marks, [s]) === null, 'the text has too many marks in a row')
    return s
  }
  swap(String.prototype, 'normalize', {
    normalize(...a) {
      given(this)
      return apply(normalize, ordered(this), a)
    },
  }.normalize)
  swap(String.prototype, 'localeCompare', {
    localeCompare(other) {
      given(this)
      return apply(localeCompare, ordered(this), [ordered(other)])
    },
  }.localeCompare)

  // The real one goes through a `length` that needs no memory.
  swap(RealString, 'raw', {
    raw(strings, ...values) {
      const raw = object(object(strings).raw)
      const length = +raw.length
      let out = ''
      for (let i = 0; i < length; i++) {
        out += RealString(raw[i])
        if (i + 1 < length && i < values.length) out += RealString(values[i])
      }
      return out
    },
  }.raw)

  // The real one does not look at the clock, and goes through a list of names for every object. A replacer is called
  // for every value, so there always is one, and it does what the list would.
  const Copies = Map
  const { get, set } = Map.prototype
  const boxes = [RealString, Number, Boolean]
  const namesIn = list => {
    const names = []
    const seen = { __proto__: null }
    for (let i = 0; i < list.length; i++) {
      let name = list[i]
      if (typeof name === 'number' || name instanceof boxes[0] || name instanceof boxes[1]) name = RealString(name)
      if (typeof name === 'string' && !seen[name]) {
        seen[name] = true
        names[names.length] = name
      }
    }
    return names
  }
  const safeStringify = (value, replacer, space) => {
    check()
    const f = typeof replacer === 'function' ? replacer : undefined
    const names = isArray(replacer) ? namesIn(replacer) : undefined
    // One copy of each object, so that a cycle is still noticed.
    const copies = new Copies()
    const only = v => {
      if (!names || typeof v !== 'object' || v === null || isArray(v) || isRawJSON(v)) return v
      if (v instanceof boxes[0] || v instanceof boxes[1] || v instanceof boxes[2]) return v
      let copy = apply(get, copies, [v])
      if (!copy) {
        copy = { __proto__: null }
        for (let i = 0; i < names.length; i++) copy[names[i]] = v[names[i]]
        apply(set, copies, [v, copy])
      }
      return copy
    }
    return stringify(value, function (key, v) {
      return f ? apply(f, this, [key, v]) : only(v)
    }, space)
  }
  swap(JSON, 'stringify', { stringify: (value, replacer, space) => safeStringify(value, replacer, space) }.stringify)

  // Text as code could make any of the above again, and compiling it takes no notice of the clock.
  const noCode = function () {
    throw new TypeError('a script can not make code from a text, as with eval or Function')
  }
  noCode.prototype = Function.prototype
  const kinds = [function () {}, async () => {}, function* () {}, async function* () {}]
  for (let i = 0; i < kinds.length; i++) swap(getPrototypeOf(kinds[i]), 'constructor', noCode)
  delete globalThis.eval

  const assigned = {
    Function: noCode,
    RegExp: SafeRegExp,
    Date: SafeDate,
    ...(kind === 'calls' ? { call, print, console: { log: print } } : {
      agent,
      parallel,
      pipeline,
      phase: title => note(`== ${text(title)}`, false),
      log: line => note(text(line), false),
    }),
    args: args === undefined ? undefined : parse(args),
  }
  const all = getOwnPropertyNames(assigned)
  for (let i = 0; i < all.length; i++) globalThis[all[i]] = assigned[all[i]]

  const show = v => (typeof v === 'string' ? v : v === undefined ? '' : safeStringify(v) ?? '')
  return {
    settle(id, ok, value) {
      const pair = waiting[id]
      delete waiting[id]
      if (ok) pair[0](parse(value))
      else pair[1](new Error(value))
    },
    watch(script) {
      const failed = e => end(false, why(e))
      const done = apply(then, script, [v => end(true, text(show(v)))])
      apply(then, done, [undefined, failed])
    },
    // Settles once every job that is queued now has run.
    async round() {
      await null
    },
  }
})
