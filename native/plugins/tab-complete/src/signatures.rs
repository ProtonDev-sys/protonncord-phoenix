//! The parameters and results of the functions people call most, for when
//! no language server is running: shown beside a suggestion, and filled
//! in when it is picked. A parameter ending in `?` is optional and is not
//! filled in. Each is written as the language's own documentation writes
//! it, Luau's as Roblox's.

use crate::blocks::Language;

/// `object.name(parameters): result`, `:name(...)` for a method of any
/// object, `.name(...)` for a member of any object, or `name(...)`.
const LUAU: &[&str] = &[
    "print(...: any)",
    "warn(...: any)",
    "error(message: any, level: number?)",
    "assert(value: any, message: string?): any",
    "pcall(f: function, ...: any): (boolean, ...any)",
    "xpcall(f: function, handler: function, ...: any): (boolean, ...any)",
    "pairs(t: table): (function, table, nil)",
    "ipairs(t: table): (function, table, number)",
    "next(t: table, index: any?): (any, any)",
    "select(index: number | string, ...: any): ...any",
    "tostring(value: any): string",
    "tonumber(value: any, base: number?): number?",
    "type(value: any): string",
    "typeof(value: any): string",
    "require(module: ModuleScript): any",
    "setmetatable(t: table, metatable: table?): table",
    "getmetatable(t: any): table?",
    "rawget(t: table, key: any): any",
    "rawset(t: table, key: any, value: any): table",
    "rawequal(a: any, b: any): boolean",
    "unpack(list: table, i: number?, j: number?): ...any",
    "tick(): number",
    "time(): number",
    "wait(seconds: number?): number",
    "spawn(callback: function)",
    "delay(seconds: number, callback: function)",
    "task.wait(duration: number?): number",
    "task.spawn(f: function | thread, ...: any): thread",
    "task.defer(f: function | thread, ...: any): thread",
    "task.delay(duration: number, f: function | thread, ...: any): thread",
    "task.cancel(thread: thread)",
    "task.synchronize()",
    "task.desynchronize()",
    "math.abs(x: number): number",
    "math.floor(x: number): number",
    "math.ceil(x: number): number",
    "math.round(x: number): number",
    "math.sqrt(x: number): number",
    "math.max(x: number, ...: number): number",
    "math.min(x: number, ...: number): number",
    "math.clamp(x: number, min: number, max: number): number",
    "math.random(m: number?, n: number?): number",
    "math.sin(x: number): number",
    "math.cos(x: number): number",
    "math.tan(x: number): number",
    "math.atan2(y: number, x: number): number",
    "math.rad(degrees: number): number",
    "math.deg(radians: number): number",
    "math.log(x: number, base: number?): number",
    "math.exp(x: number): number",
    "math.sign(x: number): number",
    "math.noise(x: number, y: number?, z: number?): number",
    "math.lerp(a: number, b: number, t: number): number",
    "string.format(format: string, ...: any): string",
    "string.sub(s: string, i: number, j: number?): string",
    "string.len(s: string): number",
    "string.lower(s: string): string",
    "string.upper(s: string): string",
    "string.rep(s: string, n: number): string",
    "string.split(s: string, separator: string?): {string}",
    "string.find(s: string, pattern: string, init: number?, plain: boolean?): (number?, number?)",
    "string.match(s: string, pattern: string, init: number?): string?",
    "string.gmatch(s: string, pattern: string): function",
    "string.gsub(s: string, pattern: string, replacement: any, n: number?): (string, number)",
    "string.byte(s: string, i: number?, j: number?): ...number",
    "string.char(...: number): string",
    "string.reverse(s: string): string",
    "table.insert(t: table, value: any)",
    "table.remove(t: table, pos: number?): any",
    "table.find(t: table, value: any, init: number?): number?",
    "table.sort(t: table, comparator: function?)",
    "table.concat(t: table, separator: string?, i: number?, j: number?): string",
    "table.clone(t: table): table",
    "table.clear(t: table)",
    "table.freeze(t: table): table",
    "table.unpack(list: table, i: number?, j: number?): ...any",
    "table.pack(...: any): table",
    "table.create(count: number, value: any?): table",
    "coroutine.create(f: function): thread",
    "coroutine.wrap(f: function): function",
    "coroutine.resume(co: thread, ...: any): (boolean, ...any)",
    "coroutine.yield(...: any): ...any",
    "coroutine.status(co: thread): string",
    "os.time(time: table?): number",
    "os.clock(): number",
    "os.date(format: string?, time: number?): string | table",
    "Instance.new(className: string, parent: Instance?): Instance",
    "Vector3.new(x: number, y: number, z: number): Vector3",
    "Vector2.new(x: number, y: number): Vector2",
    "CFrame.new(x: number, y: number, z: number): CFrame",
    "CFrame.lookAt(at: Vector3, lookAt: Vector3, up: Vector3?): CFrame",
    "CFrame.Angles(rx: number, ry: number, rz: number): CFrame",
    "CFrame.fromEulerAnglesXYZ(rx: number, ry: number, rz: number): CFrame",
    "Color3.new(r: number, g: number, b: number): Color3",
    "Color3.fromRGB(r: number, g: number, b: number): Color3",
    "Color3.fromHSV(h: number, s: number, v: number): Color3",
    "Color3.fromHex(hex: string): Color3",
    "UDim2.new(xScale: number, xOffset: number, yScale: number, yOffset: number): UDim2",
    "UDim2.fromScale(xScale: number, yScale: number): UDim2",
    "UDim2.fromOffset(xOffset: number, yOffset: number): UDim2",
    "UDim.new(scale: number, offset: number): UDim",
    "TweenInfo.new(time: number, easingStyle: Enum.EasingStyle?, easingDirection: Enum.EasingDirection?): TweenInfo",
    "BrickColor.new(name: string): BrickColor",
    "Ray.new(origin: Vector3, direction: Vector3): Ray",
    "NumberRange.new(min: number, max: number?): NumberRange",
    "NumberSequence.new(value: number): NumberSequence",
    "ColorSequence.new(color: Color3): ColorSequence",
    "RaycastParams.new(): RaycastParams",
    "OverlapParams.new(): OverlapParams",
    "Random.new(seed: number?): Random",
    ":GetService(className: string): Instance",
    ":FindFirstChild(name: string, recursive: boolean?): Instance?",
    ":FindFirstChildOfClass(className: string): Instance?",
    ":FindFirstChildWhichIsA(className: string, recursive: boolean?): Instance?",
    ":FindFirstAncestor(name: string): Instance?",
    ":FindFirstAncestorOfClass(className: string): Instance?",
    ":FindFirstDescendant(name: string): Instance?",
    ":WaitForChild(name: string, timeout: number?): Instance",
    ":GetChildren(): {Instance}",
    ":GetDescendants(): {Instance}",
    ":IsA(className: string): boolean",
    ":IsDescendantOf(ancestor: Instance): boolean",
    ":Destroy()",
    ":Clone(): Instance",
    ":ClearAllChildren()",
    ":GetAttribute(attribute: string): any",
    ":SetAttribute(attribute: string, value: any)",
    ":GetAttributes(): table",
    ":GetAttributeChangedSignal(attribute: string): RBXScriptSignal",
    ":GetPropertyChangedSignal(property: string): RBXScriptSignal",
    ":GetFullName(): string",
    ":Connect(callback: function): RBXScriptConnection",
    ":Once(callback: function): RBXScriptConnection",
    ":ConnectParallel(callback: function): RBXScriptConnection",
    ":Wait(): ...any",
    ":Disconnect()",
    ":Fire(...: any)",
    ":FireServer(...: any)",
    ":FireClient(player: Player, ...: any)",
    ":FireAllClients(...: any)",
    ":InvokeServer(...: any): ...any",
    ":InvokeClient(player: Player, ...: any): ...any",
    ":Invoke(...: any): ...any",
    ":GetPivot(): CFrame",
    ":PivotTo(targetCFrame: CFrame)",
    ":MoveTo(position: Vector3)",
    ":ScaleTo(newScaleFactor: number)",
    ":GetBoundingBox(): (CFrame, Vector3)",
    ":GetPlayers(): {Player}",
    ":GetPlayerFromCharacter(character: Model): Player?",
    ":GetPlayerByUserId(userId: number): Player?",
    ":LoadAnimation(animation: Animation): AnimationTrack",
    ":Play()",
    ":Stop()",
    ":Pause()",
    ":Create(instance: Instance, tweenInfo: TweenInfo, propertyTable: table): Tween",
    ":GetDataStore(name: string, scope: string?): DataStore",
    ":GetOrderedDataStore(name: string, scope: string?): OrderedDataStore",
    ":GetAsync(key: string): any",
    ":SetAsync(key: string, value: any): string",
    ":UpdateAsync(key: string, transformFunction: function): any",
    ":RemoveAsync(key: string): any",
    ":IncrementAsync(key: string, delta: number?): number",
    ":Raycast(origin: Vector3, direction: Vector3, raycastParams: RaycastParams?): RaycastResult?",
    ":GetPartBoundsInBox(cframe: CFrame, size: Vector3, overlapParams: OverlapParams?): {BasePart}",
    ":GetPartBoundsInRadius(position: Vector3, radius: number, overlapParams: OverlapParams?): {BasePart}",
    ":GetPartsInPart(part: BasePart, overlapParams: OverlapParams?): {BasePart}",
    ":Kick(message: string?)",
    ":TakeDamage(amount: number)",
    ":ChangeState(state: Enum.HumanoidStateType)",
    ":GetState(): Enum.HumanoidStateType",
    ":EquipTool(tool: Tool)",
    ":UnequipTools()",
    ":LoadCharacter()",
    ":BindToRenderStep(name: string, priority: number, function: function)",
    ":UnbindFromRenderStep(name: string)",
    ":IsKeyDown(keyCode: Enum.KeyCode): boolean",
    ":GetMouseLocation(): Vector2",
    ":AddTag(tag: string)",
    ":RemoveTag(tag: string)",
    ":HasTag(tag: string): boolean",
    ":GetTagged(tag: string): {Instance}",
    ":JSONEncode(input: any): string",
    ":JSONDecode(input: string): any",
    ":GenerateGUID(wrapInCurlyBraces: boolean?): string",
    ":RequestAsync(requestOptions: table): table",
    ":PostAsync(url: string, data: string): string",
    ":UserOwnsGamePassAsync(userId: number, gamePassId: number): boolean",
    ":PromptProductPurchase(player: Player, productId: number)",
    ":PromptGamePassPurchase(player: Player, gamePassId: number)",
    ":TeleportAsync(placeId: number, players: {Player}, teleportOptions: TeleportOptions?): TeleportAsyncResult",
    ":AddItem(item: Instance, lifetime: number?)",
    ":ApplyImpulse(impulse: Vector3)",
    ":SetNetworkOwner(playerInstance: Player?)",
    ":GetMass(): number",
    ":Lerp(goal: any, alpha: number): any",
    ":Inverse(): CFrame",
    ":ToWorldSpace(cf: CFrame): CFrame",
    ":ToObjectSpace(cf: CFrame): CFrame",
    ":PointToWorldSpace(point: Vector3): Vector3",
    ":PointToObjectSpace(point: Vector3): Vector3",
    ":Dot(other: Vector3): number",
    ":Cross(other: Vector3): Vector3",
    ":NextInteger(min: number, max: number): number",
    ":NextNumber(min: number?, max: number?): number",
];

const C: &[&str] = &[
    "printf(const char *format, ...): int",
    "scanf(const char *format, ...): int",
    "fprintf(FILE *stream, const char *format, ...): int",
    "sprintf(char *str, const char *format, ...): int",
    "snprintf(char *str, size_t size, const char *format, ...): int",
    "puts(const char *s): int",
    "fgets(char *s, int size, FILE *stream): char *",
    "fopen(const char *path, const char *mode): FILE *",
    "fclose(FILE *stream): int",
    "fread(void *ptr, size_t size, size_t count, FILE *stream): size_t",
    "fwrite(const void *ptr, size_t size, size_t count, FILE *stream): size_t",
    "malloc(size_t size): void *",
    "calloc(size_t count, size_t size): void *",
    "realloc(void *ptr, size_t size): void *",
    "free(void *ptr)",
    "memcpy(void *dest, const void *src, size_t n): void *",
    "memmove(void *dest, const void *src, size_t n): void *",
    "memset(void *s, int c, size_t n): void *",
    "memcmp(const void *a, const void *b, size_t n): int",
    "strlen(const char *s): size_t",
    "strcmp(const char *a, const char *b): int",
    "strncmp(const char *a, const char *b, size_t n): int",
    "strcpy(char *dest, const char *src): char *",
    "strncpy(char *dest, const char *src, size_t n): char *",
    "strcat(char *dest, const char *src): char *",
    "strchr(const char *s, int c): char *",
    "strstr(const char *haystack, const char *needle): char *",
    "atoi(const char *s): int",
    "abs(int n): int",
    "exit(int status)",
    "qsort(void *base, size_t count, size_t size, int (*compare)(const void *, const void *))",
    "rand(): int",
    "srand(unsigned seed)",
    ".push_back(value)",
    ".emplace_back(args...)",
    ".pop_back()",
    ".size(): size_t",
    ".empty(): bool",
    ".clear()",
    ".begin(): iterator",
    ".end(): iterator",
    ".insert(position, value)",
    ".erase(position)",
    ".find(value): iterator",
    ".at(index): reference",
    ".reserve(capacity)",
    ".resize(count)",
    ".substr(pos, count?): std::string",
    ".c_str(): const char *",
    ".contains(key): bool",
    "std::sort(first, last, compare?)",
    "std::find(first, last, value): iterator",
    "std::move(value)",
    "std::make_unique<T>(args...): std::unique_ptr<T>",
    "std::make_shared<T>(args...): std::shared_ptr<T>",
    "std::to_string(value): std::string",
    "std::stoi(str): int",
    "std::max(a, b)",
    "std::min(a, b)",
    "std::swap(a, b)",
    "std::getline(input, str): std::istream &",
];

const PYTHON: &[&str] = &[
    "print(*values, sep=' ', end='\\n')",
    "len(obj): int",
    "range(stop): range",
    "open(file, mode='r', encoding?): IO",
    "input(prompt?): str",
    "int(x?): int",
    "str(object?): str",
    "float(x?): float",
    "list(iterable?): list",
    "dict(**kwargs): dict",
    "set(iterable?): set",
    "enumerate(iterable, start=0): enumerate",
    "zip(*iterables): zip",
    "map(function, iterable): map",
    "filter(function, iterable): filter",
    "sorted(iterable, key=None, reverse=False): list",
    "isinstance(obj, classinfo): bool",
    "sum(iterable, start=0)",
    "min(*args)",
    "max(*args)",
    "abs(x)",
    "round(number, ndigits?)",
    "any(iterable): bool",
    "all(iterable): bool",
    "getattr(object, name, default?)",
    "setattr(object, name, value)",
    "hasattr(object, name): bool",
    ".append(object)",
    ".extend(iterable)",
    ".insert(index, object)",
    ".pop(index?)",
    ".remove(value)",
    ".index(value): int",
    ".get(key, default?)",
    ".split(sep?): list",
    ".join(iterable): str",
    ".replace(old, new): str",
    ".startswith(prefix): bool",
    ".endswith(suffix): bool",
    ".format(*args, **kwargs): str",
    ".strip(chars?): str",
];

const JAVASCRIPT: &[&str] = &[
    "parseInt(string, radix?): number",
    "parseFloat(string): number",
    "setTimeout(handler, timeout?): number",
    "setInterval(handler, timeout?): number",
    "clearTimeout(id)",
    "clearInterval(id)",
    "fetch(input, init?): Promise<Response>",
    "require(id)",
    "console.log(...data)",
    "console.error(...data)",
    "console.warn(...data)",
    "JSON.stringify(value, replacer?, space?): string",
    "JSON.parse(text, reviver?): any",
    "Math.floor(x: number): number",
    "Math.ceil(x: number): number",
    "Math.round(x: number): number",
    "Math.max(...values: number[]): number",
    "Math.min(...values: number[]): number",
    "Math.random(): number",
    "Math.abs(x: number): number",
    "Object.keys(o): string[]",
    "Object.values(o): any[]",
    "Object.entries(o): [string, any][]",
    "Object.assign(target, ...sources)",
    "Array.from(iterable): any[]",
    "Array.isArray(value): boolean",
    "Promise.all(values): Promise",
    ".push(...items): number",
    ".map(callback): any[]",
    ".filter(predicate): any[]",
    ".reduce(callback, initialValue?)",
    ".forEach(callback)",
    ".find(predicate)",
    ".findIndex(predicate): number",
    ".includes(value): boolean",
    ".indexOf(value): number",
    ".join(separator?): string",
    ".slice(start?, end?)",
    ".splice(start, deleteCount?, ...items)",
    ".split(separator): string[]",
    ".replace(pattern, replacement): string",
    ".startsWith(search): boolean",
    ".endsWith(search): boolean",
    ".then(onfulfilled?, onrejected?): Promise",
    ".catch(onrejected?): Promise",
    ".addEventListener(type, listener)",
];

const RUST: &[&str] = &[
    "String::new(): String",
    "String::from(s: &str): String",
    "Vec::new(): Vec<T>",
    "Vec::with_capacity(capacity: usize): Vec<T>",
    "HashMap::new(): HashMap<K, V>",
    "Box::new(x: T): Box<T>",
    "Some(value: T): Option<T>",
    "Ok(value: T): Result<T, E>",
    "Err(error: E): Result<T, E>",
    ".push(value: T)",
    ".pop(): Option<T>",
    ".insert(key: K, value: V): Option<V>",
    ".get(key: &K): Option<&V>",
    ".remove(key: &K): Option<V>",
    ".contains(value: &T): bool",
    ".len(): usize",
    ".is_empty(): bool",
    ".iter(): Iter<T>",
    ".map(f: F): Map",
    ".filter(predicate: P): Filter",
    ".collect(): B",
    ".unwrap(): T",
    ".expect(msg: &str): T",
    ".unwrap_or(default: T): T",
    ".clone(): Self",
    ".to_string(): String",
    ".split(pattern: P): Split",
    ".join(separator: &str): String",
];

/// What a signature is: a function's parameters and what it returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub parameters: Vec<String>,
    pub returns: &'static str,
}

/// Reads `object.name(parameters): result` into its object, the
/// separator before the name, the name and the signature.
fn read(spec: &'static str) -> Option<(&'static str, &'static str, &'static str, Signature)> {
    let open = spec.find('(')?;
    let head = &spec[..open];
    let mut depth = 0;
    let close = spec[open..].char_indices().find_map(|(at, c)| {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + at);
                }
            }
            _ => {}
        }
        None
    })?;
    let returns = spec[close + 1..].trim().strip_prefix(':').unwrap_or("").trim();
    let parameters = crate::declared::split_parameters(&spec[open + 1..close]);
    let (object, separator, name) = match ["::", ":", "."].iter().find_map(|separator| head.rfind(separator).map(|at| (at, *separator))) {
        Some((at, separator)) => (&head[..at], separator, &head[at + separator.len()..]),
        None => ("", "", head),
    };
    Some((object, separator, name, Signature { parameters, returns }))
}

fn table(language: Language) -> &'static [&'static str] {
    match language {
        Language::Luau => LUAU,
        Language::C | Language::Cpp => C,
        Language::Python => PYTHON,
        Language::JavaScript | Language::TypeScript => JAVASCRIPT,
        Language::Rust => RUST,
        Language::Other => &[],
    }
}

/// The signature of `name` after `object` and `separator` (both empty
/// for a name on its own), if it is one of the known.
pub fn signature(language: Language, object: &str, separator: &str, name: &str) -> Option<Signature> {
    table(language).iter().find_map(|spec| {
        let (of, between, called, signature) = read(spec)?;
        let fits = called == name
            && match (of, between) {
                // A global.
                ("", "") => separator.is_empty(),
                // A method or member of anything.
                ("", any) => any == separator,
                (of, between) => of == object && between == separator,
            };
        fits.then_some(signature)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_are_found_where_they_apply() {
        let print = signature(Language::Luau, "", "", "print").unwrap();
        assert_eq!(print.parameters, ["...: any"]);
        let new = signature(Language::Luau, "Instance", ".", "new").unwrap();
        assert_eq!((new.parameters.len(), new.returns), (2, "Instance"));
        assert!(signature(Language::Luau, "Vector3", ".", "floor").is_none());
        let find = signature(Language::Luau, "workspace", ":", "FindFirstChild").unwrap();
        assert_eq!(find.returns, "Instance?");
        assert!(signature(Language::Luau, "", "", "FindFirstChild").is_none());
        assert_eq!(signature(Language::Cpp, "std", "::", "sort").unwrap().parameters, ["first", "last", "compare?"]);
        assert_eq!(signature(Language::Python, "", "", "range").unwrap().returns, "range");
        // Every entry reads.
        for language in Language::ALL {
            for spec in table(language) {
                assert!(read(spec).is_some(), "{spec}");
            }
        }
    }
}
