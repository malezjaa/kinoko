// The engine side of SceneScript, run once after WE's baseclasses.js. Scene state lives in Rust
// and is reached through the natives `__get`, `__set`, `__find`, `__parent`, `__count` and
// `__log`; everything here is plain bookkeeping around them.
(function () {
	'use strict';
	const g = globalThis;
	const native = {
		get: __get, set: __set, find: __find, parent: __parent, count: __count, log: __log,
	};
	for (const name of ['__get', '__set', '__find', '__parent', '__count', '__log']) delete g[name];

	// Property types, for turning values both ways.
	const VECTORS = new Set(['origin', 'scale', 'angles', 'color']);
	const NUMBERS = new Set(['alpha', 'pointsize', 'maxwidth', 'padding', 'brightness']);
	const STRINGS = new Set(['text', 'horizontalalign', 'verticalalign']);
	const READ_ONLY = new Set(['name', 'id', 'size']);
	const PROPERTIES = [...VECTORS, ...NUMBERS, ...STRINGS, ...READ_ONLY, 'visible'];

	function toScript(value) {
		if (!Array.isArray(value)) return value;
		if (value.length === 2) return new Vec2(value[0], value[1]);
		if (value.length === 4) return new Vec4(value[0], value[1], value[2], value[3]);
		return new Vec3(value[0], value[1], value[2]);
	}

	// What `thisObject` is to a script on one of an effect's properties.
	function effect(node, index) {
		const property = `effect:${index}:visible`;
		return {
			get visible() { return native.get(node, property); },
			set visible(v) { native.set(node, property, !!v); },
			getAnimation: animation,
		};
	}

	function toScene(property, value) {
		if (VECTORS.has(property)) {
			if (typeof value === 'number') return [value, value, value];
			if (typeof value === 'string') value = new Vec3(value);
			if (value === null || typeof value !== 'object') return undefined;
			return [Number(value.x) || 0, Number(value.y) || 0, Number(value.z) || 0];
		}
		if (NUMBERS.has(property)) return Number(value);
		if (STRINGS.has(property)) return String(value);
		if (property === 'visible' || property.endsWith(':visible')) return !!value;
		// Effect constants: numbers, or vectors.
		if (property.startsWith('effect:')) {
			if (typeof value === 'number' || typeof value === 'boolean') return Number(value);
			if (typeof value === 'string') value = new Vec3(value);
			if (value === null || typeof value !== 'object') return undefined;
			return ['x', 'y', 'z', 'w'].filter((k) => k in value).map((k) => Number(value[k]) || 0);
		}
		return undefined;
	}

	// Nothing in the scene plays textures frame by frame or makes layers yet; these keep
	// scripts that ask going.
	function animation() {
		return {
			frameCount: 1, rate: 1,
			getFrame() { return 0; }, setFrame() {},
			play() {}, pause() {}, stop() {}, isPlaying() { return false; },
		};
	}

	const handles = [];
	function layer(i) {
		if (typeof i !== 'number' || i < 0) return null;
		if (handles[i]) return handles[i];
		const h = {};
		for (const p of PROPERTIES) {
			Object.defineProperty(h, p, {
				enumerable: true,
				get() { return toScript(native.get(i, p)); },
				set(v) {
					if (READ_ONLY.has(p)) return;
					const value = toScene(p, v);
					if (value !== undefined) native.set(i, p, value);
				},
			});
		}
		Object.assign(h, {
			getParent() { return layer(native.parent(i)); },
			getTextureAnimation: animation,
			getAnimationLayer: animation,
			getAnimationLayerCount() { return 0; },
			getAnimation: animation,
			getTransformMatrix() { return new Mat4(); },
			getEffect() { return null; },
			getEffectCount() { return 0; },
			play() {}, pause() {}, stop() {}, isPlaying() { return false; },
		});
		handles[i] = h;
		return h;
	}

	const scripts = [];
	let current = null;
	g.__index = -1;

	function hide(name, value) {
		Object.defineProperty(g, name, { value, writable: true, configurable: true });
	}

	Object.defineProperty(g, 'thisLayer', { get() { return current ? layer(current.node) : undefined; } });
	Object.defineProperty(g, 'thisObject', {
		get() {
			if (!current) return undefined;
			const fx = /^effect:(\d+):/.exec(current.property);
			return fx ? effect(current.node, Number(fx[1])) : layer(current.node);
		},
	});

	hide('thisScene', {
		getLayer(name) {
			if (typeof name === 'object' && name !== null) return name;
			return layer(native.find(String(name)));
		},
		getLayerCount() { return native.count(); },
		getLayerByIndex(i) { return layer(i); },
		getLayerIndex(handle) { return handles.indexOf(handle); },
		enumerateLayers() {
			const out = [];
			for (let i = 0; i < native.count(); i++) out.push(layer(i));
			return out;
		},
		createLayer() { return layer(-1) || {}; },
		destroyLayer() {},
		sortLayer() {},
	});

	let size = new Vec2(1920, 1080);
	const audio = {};
	const timers = [];
	const engine = {
		AUDIO_RESOLUTION_16: 16, AUDIO_RESOLUTION_32: 32, AUDIO_RESOLUTION_64: 64,
		frametime: 0, runtime: 0, timeOfDay: 0,
		get canvasSize() { return new Vec2(size); },
		get screenResolution() { return new Vec2(size); },
		userProperties: {},
		isDesktopDevice() { return true; },
		isMobileDevice() { return false; },
		isWallpaper() { return true; },
		isScreensaver() { return false; },
		isRunningInEditor() { return false; },
		isPortrait() { return size.y > size.x; },
		isLandscape() { return size.x >= size.y; },
		openUserShortcut() {},
		// Silence, until audio is captured.
		registerAudioBuffers(n) {
			n = [16, 32, 64].includes(n) ? n : 16;
			return audio[n] || (audio[n] = {
				average: new Float32Array(n), left: new Float32Array(n), right: new Float32Array(n),
			});
		},
		registerAsset(file) { return { file: String(file) }; },
		setTimeout(callback, delay) { return timer(callback, delay, false); },
		setInterval(callback, delay) { return timer(callback, delay, true); },
		clearTimeout(t) { if (t) t.stop(); },
		clearInterval(t) { if (t) t.stop(); },
	};
	hide('engine', engine);

	function timer(callback, delay, repeat) {
		const seconds = Math.max(0, Number(delay) || 0) / 1000;
		const t = {
			callback, script: current, due: engine.runtime + seconds,
			every: repeat ? Math.max(seconds, 0.001) : 0, dead: false,
			stop() { t.dead = true; },
		};
		timers.push(t);
		return t;
	}

	// The pointer rests at the scene's centre until it is tracked.
	hide('input', {
		get cursorWorldPosition() { return new Vec3(size.x / 2, size.y / 2, 0); },
		get cursorScreenPosition() { return new Vec2(size.x / 2, size.y / 2); },
		cursorLeftDown: false,
	});

	hide('shared', {});

	// Kept for this run only.
	const stored = {};
	hide('localStorage', {
		LOCATION_GLOBAL: 'global', LOCATION_SCREEN: 'screen',
		get(key) { return stored[key]; },
		set(key, value) { stored[key] = value; },
		delete(key) { const had = key in stored; delete stored[key]; return had; },
		clear() { for (const k of Object.keys(stored)) delete stored[k]; },
	});

	const text = (args) => Array.prototype.map.call(args, (v) => {
		if (typeof v === 'object' && v !== null && v.toString === Object.prototype.toString) {
			try { return JSON.stringify(v); } catch (e) { /* cyclic */ }
		}
		return String(v);
	}).join(' ');
	hide('console', {
		log() { native.log(0, text(arguments)); },
		info() { native.log(0, text(arguments)); },
		debug() { native.log(0, text(arguments)); },
		warn() { native.log(1, text(arguments)); },
		error() { native.log(1, text(arguments)); },
	});

	// A script that keeps throwing stops being called, so one broken script can't flood the log.
	const MAX_ERRORS = 3;
	function call(script, what, f) {
		if (script.dead) return undefined;
		const previous = current;
		current = script;
		g.__index = script.index;
		try {
			const out = f();
			script.errors = 0;
			return out;
		} catch (e) {
			script.errors += 1;
			native.log(1, `${script.property} ${what}: ${e}${e && e.stack ? '\n' + e.stack : ''}`);
			if (script.errors >= MAX_ERRORS) script.dead = true;
			return undefined;
		} finally {
			current = previous;
			g.__index = -1;
		}
	}

	function value(script) {
		return toScript(native.get(script.node, script.property));
	}

	function assign(script, v) {
		if (v === undefined) return;
		const out = toScene(script.property, v);
		if (out !== undefined) native.set(script.node, script.property, out);
	}

	hide('__setup', function (width, height, userProperties) {
		size = new Vec2(width, height);
		try {
			engine.userProperties = _Internal.convertUserProperties(userProperties);
		} catch (e) {
			native.log(1, `user properties: ${e}`);
		}
	});

	// Makes the script about to load the current one, so its top level sees its own layer.
	hide('__begin', function (node, property) {
		current = { node, property, index: scripts.length, errors: 0, dead: false };
		g.__index = current.index;
	});

	hide('__register', function (exports, properties) {
		const script = current;
		current = null;
		g.__index = -1;
		script.exports = exports;
		call(script, 'scriptproperties', () => _Internal.updateScriptProperties(exports, properties));
		scripts.push(script);
	});

	hide('__abandon', function () {
		current = null;
		g.__index = -1;
	});

	hide('__kill', function (index) {
		if (scripts[index]) scripts[index].dead = true;
	});

	function hook(name, ...args) {
		for (const s of scripts) {
			const f = s.exports[name];
			if (typeof f === 'function') call(s, name, () => f(...args));
		}
	}

	hide('__init', function () {
		for (const s of scripts) {
			const f = s.exports.init;
			if (typeof f === 'function') call(s, 'init', () => assign(s, f(value(s))));
		}
		hook('applyUserProperties', engine.userProperties);
		// Nothing is playing: what WE tells scripts when no media session is active.
		hook('mediaPlaybackChanged', { state: MediaPlaybackEvent.PLAYBACK_STOPPED });
		hook('mediaThumbnailChanged', {
			hasThumbnail: false,
			primaryColor: new Vec3(0), secondaryColor: new Vec3(0), tertiaryColor: new Vec3(0),
			textColor: new Vec3(1), highContrastColor: new Vec3(1),
		});
	});

	hide('__frame', function (dt, runtime) {
		engine.frametime = dt;
		engine.runtime = runtime;
		const now = new Date();
		engine.timeOfDay = (now.getHours() * 3600 + now.getMinutes() * 60 + now.getSeconds()) / 86400;
		for (let i = 0; i < timers.length;) {
			const t = timers[i];
			if (!t.dead && runtime >= t.due) {
				if (t.every > 0) t.due = Math.max(t.due + t.every, runtime);
				else t.dead = true;
				if (t.script) call(t.script, 'timer', t.callback);
				else t.callback();
			}
			if (t.dead) timers.splice(i, 1);
			else i++;
		}
		for (const s of scripts) {
			const f = s.exports.update;
			if (typeof f === 'function') call(s, 'update', () => assign(s, f(value(s))));
		}
	});

	hide('__updates', function () {
		return scripts.some((s) => typeof s.exports.update === 'function') || timers.length > 0;
	});
})();
