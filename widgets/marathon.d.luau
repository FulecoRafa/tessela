-- Editor types for marathon's Luau extensions, on top of the generated
-- core types (luau-lsp: --definitions=types/tessela.d.luau
-- --definitions=widgets/marathon.d.luau). This file covers what the
-- schemas do not: the `service` and `timer` module preludes and
-- marathon's own components.

export type CallResult = { ok: boolean, value: any?, error: string? }

export type Service = {
	-- Current value first, then every change; nil while the service is down.
	subscribe: (self: Service, path: string) -> Signal<any?>,
	call: (self: Service, method: string, args: any?, callback: ((CallResult) -> ())?) -> (),
	-- For event props; event data (e.g. scroll delta) arrives in the call args as `event`.
	action: (self: Service, method: string, args: { [string]: any }?) -> Action,
}

-- Errors unless the manifest lists "service:<name>".
declare function use(name: string): Service
-- Capability "timer". Both return a function that cancels the timer; timers
-- stop with the code that started them. `every` is at least 16 ms apart.
declare function after(ms: number, fn: () -> ()): () -> ()
declare function every(ms: number, fn: () -> ()): () -> ()

-- marathon's own component (falls back to Icon + Progress).
declare function Meter(props: { key: Key?, icon: Bind<string>?, label: Bind<string>?, value: Bind<number> }): Node
