-- Core prelude: signals, log and component constructors. Runs before module
-- preludes and before the sandbox is sealed; everything here becomes
-- read-only for the extension. `__host` and `__rt` are removed afterwards,
-- so extensions only reach the host through these wrappers.

local host = __host

-- Signal objects are empty proxies; their id lives here, out of the
-- extension's reach, so `s.id = 42` cannot retarget a signal.
local ids = setmetatable({}, { __mode = "k" })

local Signal = {}
Signal.__index = Signal
Signal.__metatable = "locked"
function Signal.__call(self) return host.get(ids[self]) end
function Signal.__tostring(self) return "signal#" .. tostring(ids[self]) end
function Signal.__newindex() error("signals are read-only; use :set()", 2) end
function Signal:get() return host.get(ids[self]) end
function Signal:peek() return host.peek(ids[self]) end
function Signal:set(v) host.set(ids[self], v) end
function Signal:update(f) host.set(ids[self], f(host.peek(ids[self]))) end

local function wrap(id)
	local s = setmetatable({}, Signal)
	ids[s] = id
	return s
end

function signal(initial)
	return wrap(host.new(initial))
end

-- Like `signal`, but the value survives reloads of this extension.
function persist(key, initial)
	return wrap(host.persist(key, initial))
end

function log(...)
	local parts = table.pack(...)
	for i = 1, parts.n do parts[i] = tostring(parts[i]) end
	host.log(table.concat(parts, " ", 1, parts.n))
end

-- Builder blocks. A function given as a child runs as a block: components
-- constructed while it runs, and not passed to another component, become
-- its children, as in a Kotlin or Compose builder:
--
--   Column { gap = 4, function()
--   	Text "title"
--   	if open() then Text "details" end
--   	each(items, function(i) Text(i.name) end)
--   end }
--
-- The block is still a binding: it re-runs when a signal it reads changes.
-- A block that returns a value gives that value instead, so
-- `function() return Text "x" end` keeps working.
local stack = {} -- one list per running block; `false` stops collection
local claimed = setmetatable({}, { __mode = "k" })

local function emit(v)
	local c = stack[#stack]
	if c and (type(v) == "table" or type(v) == "function") then
		table.insert(c, v)
	end
	return v
end

local function claim(v)
	if type(v) == "table" or type(v) == "function" then claimed[v] = true end
end

-- Runs `f` with `collector` on top of the stack, popping it on error too.
-- A CPU-budget error can fire again before the pop runs; the engine clears
-- the stack whenever the host enters the guest (see the end of this file).
local function within(collector, f, ...)
	table.insert(stack, collector)
	local r = table.pack(pcall(f, ...))
	table.remove(stack)
	if not r[1] then error(r[2], 0) end
	return table.unpack(r, 2, r.n)
end

-- A derived value: `fn` re-runs when what it reads changes, and code that
-- reads the memo re-runs only when the result differs.
function memo(fn)
	-- Components built while computing a memo are its value, not children
	-- of the block that read it.
	return wrap(host.memo(function(...) return within(false, fn, ...) end))
end

-- An empty Lua table reaches the host as `{}`, an object, not an empty
-- list; "no children" has to be nil.
local function nonempty(list)
	return if #list > 0 then list else nil
end

local function block(f)
	return function(...)
		local collected = {}
		local r = within(collected, f, ...)
		if r ~= nil then return r end
		local out = {}
		for _, v in collected do
			if not claimed[v] then table.insert(out, v) end
		end
		return nonempty(out)
	end
end

local function isReactive(v)
	return ids[v] ~= nil or type(v) == "function"
end

local function read(v)
	if ids[v] then return v() end
	if type(v) == "function" then return v() end
	return v
end

-- `yes` when `cond` holds, else `no` (both optional nodes or blocks). A
-- signal or function `cond` makes it reactive.
function when(cond, yes, no)
	claim(yes)
	claim(no)
	local function pick(c)
		local v = if c then yes else no
		if type(v) == "function" then return block(v)() end
		return v
	end
	if isReactive(cond) then
		return emit(function() return pick(read(cond)) end)
	end
	return emit(pick(cond))
end

-- One child (or block) per item of `list`, an array or a signal/function
-- giving one; `fn(item, index)`. Reactive when `list` is.
function each(list, fn)
	local item = block(fn)
	local function build(items)
		if items == nil then return nil end
		-- Only arrays: a map has no order, and its children would jump around.
		if type(items) ~= "table" or ids[items] or (#items == 0 and next(items) ~= nil) then
			error("each: expected a list (an array), got " .. (if type(items) == "table" then "a table with keys" else typeof(items)), 0)
		end
		local out = {}
		for i, v in ipairs(items) do
			local r = item(v, i)
			if r ~= nil then
				claim(r)
				table.insert(out, r)
			end
		end
		return nonempty(out)
	end
	if isReactive(list) then
		return emit(function() return build(read(list)) end)
	end
	return emit(build(list))
end

local function component(kind, shorthand)
	return function(props)
		local out = { type = kind }
		if type(props) == "function" and not shorthand and not ids[props] then
			-- `Column(function() ... end)`: a block of children
			props = { props }
		elseif type(props) ~= "table" or ids[props] then
			-- `Text "hi"`, `Text(sig)` and `Text(function() ... end)` shorthands
			if props ~= nil and shorthand then out[shorthand] = props end
			props = {}
		end
		local children = props.children or {}
		for k, v in pairs(props) do
			if type(k) == "number" then
				children[k] = v
			elseif k ~= "children" then
				out[k] = v
			end
		end
		for i, v in children do
			claim(v)
			if type(v) == "function" and not ids[v] then children[i] = block(v) end
		end
		if #children > 0 then out.children = children end
		for k, v in pairs(out) do
			claim(v)
			-- A signal passed directly as a prop binds to it.
			if ids[v] then
				local s = v
				out[k] = function() return s() end
			end
		end
		return emit(out)
	end
end

for _, c in host.components do
	_G[c.name] = component(c.name, c.shorthand)
end

-- Private helpers for module preludes; removed before extension code runs.
__rt = {
	invoke = host.invoke,
	wrap = wrap,
	isSignal = function(v) return ids[v] ~= nil end,
	-- A declarative action: the host calls the module when the event fires,
	-- without running any extension code.
	action = function(module, func, args)
		return table.freeze({ ["$action"] = { module = module, func = func, args = args } })
	end,
}

-- For the engine, run before each entry from the host (load, binding,
-- handler): no block is running then.
return function() table.clear(stack) end
