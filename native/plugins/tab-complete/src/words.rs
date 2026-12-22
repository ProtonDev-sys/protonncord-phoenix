//! What the plugin knows of each language without a language server: its
//! keywords, the names everyone uses (Roblox's globals and services, C++'s
//! standard library, ...), and what follows `math.`, `std::` and the like.

use crate::blocks::Language;

/// What a suggestion is, shown as a short tag on its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Keyword,
    Function,
    Method,
    Property,
    Event,
    Variable,
    Type,
    Module,
    Constant,
    Service,
    Snippet,
    /// A word from the message itself.
    Word,
}

impl Kind {
    /// A Language Server Protocol completion kind.
    pub fn from_lsp(kind: u64) -> Self {
        match kind {
            2 => Self::Method,
            3 | 4 => Self::Function,
            5 | 10 => Self::Property,
            6 => Self::Variable,
            7 | 8 | 13 | 22 | 25 => Self::Type,
            9 => Self::Module,
            12 | 20 | 21 => Self::Constant,
            14 => Self::Keyword,
            15 => Self::Snippet,
            23 => Self::Event,
            _ => Self::Word,
        }
    }
}

/// A list of names of one kind, written as one string.
type Names = (Kind, &'static str);

const LUAU: &[Names] = &[
    (Kind::Keyword, "and break continue do else elseif end false for function if in local nil not or repeat return then true until while export type typeof"),
    (Kind::Variable, "game workspace script plugin shared _G _VERSION"),
    (
        Kind::Function,
        "print warn error assert pcall xpcall require select tostring tonumber pairs ipairs next unpack setmetatable getmetatable rawget rawset rawequal rawlen newproxy gcinfo tick time elapsedTime wait delay spawn",
    ),
    (Kind::Module, "math string table task coroutine debug buffer bit32 utf8 os vector"),
    (
        Kind::Type,
        "Instance Vector3 Vector2 Vector3int16 Vector2int16 CFrame Color3 UDim UDim2 BrickColor Enum Ray RaycastParams RaycastResult OverlapParams TweenInfo NumberRange NumberSequence NumberSequenceKeypoint ColorSequence ColorSequenceKeypoint Rect Region3 PhysicalProperties Random DateTime Axes Faces Font SharedTable Content",
    ),
];

const LUAU_MEMBERS: &[(&str, Kind, &str)] = &[
    ("math", Kind::Function, "abs acos asin atan atan2 ceil clamp cos cosh deg exp floor fmod frexp ldexp lerp log log10 map max min modf noise pow rad random randomseed round sign sin sinh sqrt tan tanh"),
    ("math", Kind::Constant, "huge pi"),
    ("string", Kind::Function, "byte char find format gmatch gsub len lower match pack packsize rep reverse split sub unpack upper"),
    ("table", Kind::Function, "clear clone concat create find freeze insert isfrozen maxn move pack remove sort unpack"),
    ("task", Kind::Function, "spawn defer delay wait cancel desynchronize synchronize"),
    ("coroutine", Kind::Function, "close create isyieldable resume running status wrap yield"),
    ("os", Kind::Function, "clock date difftime time"),
    ("debug", Kind::Function, "traceback info profilebegin profileend setmemorycategory resetmemorycategory dumpcodesize"),
    (
        "buffer",
        Kind::Function,
        "create fromstring tostring len copy fill readi8 readu8 readi16 readu16 readi32 readu32 readf32 readf64 writei8 writeu8 writei16 writeu16 writei32 writeu32 writef32 writef64 readstring writestring readbits writebits",
    ),
    ("bit32", Kind::Function, "arshift band bnot bor btest bxor byteswap countlz countrz extract lrotate lshift replace rrotate rshift"),
    ("utf8", Kind::Function, "char codepoint codes len offset"),
    ("utf8", Kind::Constant, "charpattern"),
    ("vector", Kind::Function, "create magnitude normalize cross dot angle floor ceil abs sign clamp max min"),
    ("Instance", Kind::Function, "new fromExisting"),
    ("Vector3", Kind::Function, "new FromNormalId FromAxis"),
    ("Vector3", Kind::Constant, "zero one xAxis yAxis zAxis"),
    ("Vector2", Kind::Function, "new"),
    ("Vector2", Kind::Constant, "zero one xAxis yAxis"),
    ("CFrame", Kind::Function, "new lookAt lookAlong Angles fromEulerAngles fromEulerAnglesXYZ fromEulerAnglesYXZ fromOrientation fromAxisAngle fromMatrix"),
    ("CFrame", Kind::Constant, "identity"),
    ("Color3", Kind::Function, "new fromRGB fromHSV fromHex toHSV"),
    ("UDim2", Kind::Function, "new fromScale fromOffset"),
    ("UDim", Kind::Function, "new"),
    ("TweenInfo", Kind::Function, "new"),
    ("RaycastParams", Kind::Function, "new"),
    ("OverlapParams", Kind::Function, "new"),
    ("NumberRange", Kind::Function, "new"),
    ("NumberSequence", Kind::Function, "new"),
    ("ColorSequence", Kind::Function, "new"),
    ("Random", Kind::Function, "new"),
    ("BrickColor", Kind::Function, "new random palette White Black Red Blue Green Yellow Gray DarkGray"),
    ("DateTime", Kind::Function, "now fromUnixTimestamp fromUnixTimestampMillis fromIsoDate fromLocalTime fromUniversalTime"),
    ("Font", Kind::Function, "new fromEnum fromName fromId"),
    (
        "Enum",
        Kind::Type,
        "KeyCode UserInputType UserInputState Material EasingStyle EasingDirection HumanoidStateType PartType SurfaceType Font NormalId RaycastFilterType PlaybackState TextXAlignment TextYAlignment SortOrder FillDirection HorizontalAlignment VerticalAlignment AutomaticSize ScaleType ZIndexBehavior CameraType RenderPriority AnimationPriority ActuatorType ContextActionResult CoreGuiType HumanoidRigType Technology",
    ),
];

/// Methods called with `:` on whatever a Roblox value is.
const LUAU_METHODS: &str = "GetService FindFirstChild FindFirstChildOfClass FindFirstChildWhichIsA FindFirstAncestor FindFirstAncestorOfClass FindFirstAncestorWhichIsA FindFirstDescendant WaitForChild GetChildren GetDescendants IsA IsDescendantOf IsAncestorOf Destroy Clone ClearAllChildren GetAttribute SetAttribute GetAttributes GetAttributeChangedSignal GetPropertyChangedSignal GetFullName Connect Once Wait ConnectParallel Disconnect Fire FireServer FireClient FireAllClients InvokeServer InvokeClient Invoke GetPivot PivotTo MoveTo ScaleTo GetBoundingBox GetPlayers GetPlayerFromCharacter GetPlayerByUserId LoadAnimation Play Stop Pause Resume Create GetDataStore GetOrderedDataStore GetAsync SetAsync UpdateAsync RemoveAsync IncrementAsync Raycast Blockcast Spherecast Shapecast GetPartBoundsInBox GetPartBoundsInRadius GetPartsInPart Kick TakeDamage ChangeState GetState EquipTool UnequipTools LoadCharacter BindToRenderStep UnbindFromRenderStep IsKeyDown GetMouseLocation AddTag RemoveTag HasTag GetTags GetTagged GetInstanceAddedSignal GetInstanceRemovedSignal JSONEncode JSONDecode GenerateGUID GetAsync PostAsync RequestAsync UserOwnsGamePassAsync PromptProductPurchase PromptGamePassPurchase TeleportAsync AddItem ApplyImpulse ApplyAngularImpulse SetNetworkOwner GetMass GetConnectedParts Lerp Inverse ToWorldSpace ToObjectSpace PointToWorldSpace PointToObjectSpace VectorToWorldSpace VectorToObjectSpace GetComponents ToEulerAnglesXYZ ToOrientation Dot Cross Angle FuzzyEq Max Min Abs Ceil Floor Sign NextInteger NextNumber NextUnitVector Shuffle";

/// What follows `.` on whatever a Roblox value is.
const LUAU_PROPERTIES: &[Names] = &[
    (
        Kind::Property,
        "Parent Name ClassName Archivable Position CFrame Size Anchored CanCollide CanTouch CanQuery Massless Transparency Color BrickColor Material Reflectance Orientation Rotation AssemblyLinearVelocity AssemblyAngularVelocity Character Humanoid HumanoidRootPart PrimaryPart Health MaxHealth WalkSpeed JumpPower JumpHeight UseJumpPower MoveDirection RootPart LocalPlayer PlayerGui PlayerScripts Backpack StarterGear UserId DisplayName AccountAge Team TeamColor Neutral Value Text TextColor3 TextSize TextScaled Font FontFace BackgroundColor3 BackgroundTransparency BorderSizePixel AnchorPoint Visible Enabled ZIndex LayoutOrder Image ImageColor3 ImageTransparency CurrentCamera FieldOfView CameraType CameraSubject Focus Gravity Magnitude Unit X Y Z LookVector RightVector UpVector XVector YVector ZVector Scale Offset Min Max Keypoints Instance Normal Distance Material Hit Target Origin Direction Velocity Brightness Range Shadows SoundId Volume Looped Playing TimePosition TimeLength PlaybackSpeed AnimationId Length Priority IsPlaying Speed Adornee Attachment0 Attachment1 Part0 Part1 C0 C1 MaxDistance HoldDuration ActionText ObjectText KeyboardKeyCode",
    ),
    (
        Kind::Event,
        "Changed ChildAdded ChildRemoved DescendantAdded DescendantRemoving AncestryChanged Destroying Touched TouchEnded Died HealthChanged StateChanged Running Jumping MoveToFinished CharacterAdded CharacterRemoving CharacterAppearanceLoaded PlayerAdded PlayerRemoving Chatted MouseButton1Click MouseButton1Down MouseButton1Up MouseButton2Click MouseEnter MouseLeave Activated FocusLost InputBegan InputChanged InputEnded OnServerEvent OnClientEvent OnServerInvoke OnClientInvoke OnInvoke Event Heartbeat RenderStepped Stepped PreRender PreSimulation PostSimulation Completed Ended Stopped Triggered PromptTriggered KeyframeReached",
    ),
];

/// Roblox's services, as `GetService("...")` names them.
pub const ROBLOX_SERVICES: &str = "Players Workspace ReplicatedStorage ReplicatedFirst ServerStorage ServerScriptService StarterGui StarterPack StarterPlayer Lighting SoundService TweenService RunService UserInputService ContextActionService HttpService DataStoreService MemoryStoreService MessagingService MarketplaceService TeleportService CollectionService PhysicsService PathfindingService Debris TextService TextChatService Teams BadgeService GroupService InsertService LocalizationService ProximityPromptService GuiService HapticService VRService AnalyticsService PolicyService SocialService AssetService ContentProvider AvatarEditorService ChangeHistoryService Selection ConfigService ExperienceNotificationService";

const C_KEYWORDS: &str = "auto break case char const continue default do double else enum extern float for goto if inline int long register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while bool true false";
const CPP_KEYWORDS: &str = "alignas alignof auto bool break case catch char char8_t char16_t char32_t class concept const consteval constexpr constinit const_cast continue co_await co_return co_yield decltype default delete do double dynamic_cast else enum explicit export extern false float for friend goto if inline int long mutable namespace new noexcept nullptr operator override final private protected public register reinterpret_cast requires return short signed sizeof static static_assert static_cast struct switch template this thread_local throw true try typedef typeid typename union unsigned using virtual void volatile wchar_t while";
const C_FUNCTIONS: &str = "printf scanf fprintf sprintf snprintf puts fputs fgets getchar putchar fopen fclose fread fwrite fseek ftell malloc calloc realloc free memcpy memmove memset memcmp strlen strcmp strncmp strcpy strncpy strcat strchr strstr strtol strtod atoi atof abs exit qsort bsearch rand srand time main";
const C_TYPES: &str = "size_t ptrdiff_t int8_t int16_t int32_t int64_t uint8_t uint16_t uint32_t uint64_t intptr_t uintptr_t FILE NULL EOF";
const STD: &[Names] = &[
    (
        Kind::Type,
        "string string_view vector array map unordered_map set unordered_set multimap multiset deque list forward_list queue priority_queue stack pair tuple optional variant any function unique_ptr shared_ptr weak_ptr thread jthread mutex shared_mutex lock_guard unique_lock scoped_lock condition_variable atomic span byte bitset ifstream ofstream fstream stringstream ostringstream istringstream runtime_error logic_error exception invalid_argument out_of_range size_t uint8_t int32_t int64_t uint32_t uint64_t numeric_limits hash initializer_list",
    ),
    (Kind::Variable, "cout cin cerr clog endl nullopt"),
    (
        Kind::Function,
        "move forward swap exchange sort stable_sort find find_if count count_if accumulate reduce transform for_each min max clamp abs size begin end make_unique make_shared make_pair make_tuple get tie to_string stoi stol stoll stod stof getline format print println iota fill copy copy_if reverse unique remove remove_if erase erase_if lower_bound upper_bound binary_search any_of all_of none_of min_element max_element distance advance next prev back_inserter",
    ),
    (Kind::Module, "chrono filesystem ranges views this_thread placeholders literals"),
];
const CPP_METHODS: &str = "size empty push_back emplace_back pop_back push_front pop_front front back begin end cbegin cend rbegin rend insert emplace erase clear find count contains at data reserve resize capacity shrink_to_fit substr c_str length append starts_with ends_with get reset release swap first second value has_value value_or try_emplace insert_or_assign lock unlock join detach joinable load store top push pop";
const CPP_HEADERS: &str = "iostream vector string string_view map unordered_map set unordered_set algorithm memory utility functional optional variant array deque list queue stack tuple numeric cmath cstdio cstdlib cstring cstdint chrono thread mutex atomic fstream sstream iomanip filesystem format print ranges span limits type_traits cassert stdexcept iterator bitset random regex concepts";
const C_HEADERS: &str = "stdio.h stdlib.h string.h stdint.h stdbool.h stddef.h math.h assert.h ctype.h time.h limits.h errno.h";

const PYTHON: &[Names] = &[
    (Kind::Keyword, "False None True and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield match case self"),
    (
        Kind::Function,
        "print input len range enumerate zip map filter sorted reversed sum min max abs round int float str bool list dict set tuple open isinstance issubclass type hasattr getattr setattr delattr super repr format iter next any all chr ord hex bin divmod pow id hash vars dir help callable staticmethod classmethod property",
    ),
    (Kind::Module, "os sys math random json re time datetime collections itertools functools pathlib typing subprocess asyncio dataclasses"),
    (Kind::Type, "Exception ValueError TypeError KeyError IndexError RuntimeError StopIteration AttributeError NotImplementedError"),
];
const PYTHON_MEMBERS: &[(&str, Kind, &str)] = &[
    ("os", Kind::Function, "getcwd listdir mkdir makedirs remove rename walk getenv system"),
    ("os", Kind::Module, "path environ"),
    ("path", Kind::Function, "join exists isfile isdir basename dirname splitext abspath expanduser getsize"),
    ("sys", Kind::Variable, "argv path stdin stdout stderr platform version"),
    ("sys", Kind::Function, "exit"),
    ("math", Kind::Function, "sqrt floor ceil sin cos tan atan2 log log10 exp pow fabs gcd isclose radians degrees hypot"),
    ("math", Kind::Constant, "pi e inf nan tau"),
    ("random", Kind::Function, "random randint choice choices shuffle sample uniform seed"),
    ("json", Kind::Function, "loads dumps load dump"),
    ("re", Kind::Function, "match search findall finditer sub split compile fullmatch escape"),
    ("time", Kind::Function, "time sleep perf_counter monotonic strftime"),
    ("asyncio", Kind::Function, "run sleep gather create_task wait_for Queue Event Lock"),
];
const PYTHON_METHODS: &str = "append extend insert pop remove index count sort reverse copy clear keys values items get update setdefault split rsplit join strip lstrip rstrip replace startswith endswith lower upper title format find encode decode read write readline readlines close splitlines isdigit isalpha";

const JAVASCRIPT: &[Names] = &[
    (Kind::Keyword, "async await break case catch class const continue debugger default delete do else export extends false finally for function if import in instanceof let new null of return static super switch this throw true try typeof undefined var void while yield"),
    (
        Kind::Variable,
        "console Math JSON Object Array Promise Number String Boolean Date Map Set WeakMap WeakSet Symbol BigInt Error TypeError RegExp document window globalThis process module exports require Intl Reflect Proxy",
    ),
    (Kind::Function, "setTimeout setInterval clearTimeout clearInterval queueMicrotask fetch parseInt parseFloat isNaN isFinite structuredClone encodeURIComponent decodeURIComponent"),
];
const TYPESCRIPT_KEYWORDS: &str = "interface type enum implements declare readonly namespace abstract as keyof infer never unknown any satisfies string number boolean private protected public";
const JAVASCRIPT_MEMBERS: &[(&str, Kind, &str)] = &[
    ("console", Kind::Function, "log error warn info debug table time timeEnd trace assert group groupEnd"),
    ("Math", Kind::Function, "abs ceil floor round max min pow sqrt random sign trunc log log2 log10 sin cos tan atan2 hypot cbrt exp"),
    ("Math", Kind::Constant, "PI E"),
    ("JSON", Kind::Function, "parse stringify"),
    ("Object", Kind::Function, "keys values entries assign freeze fromEntries create defineProperty getPrototypeOf groupBy"),
    ("Array", Kind::Function, "from isArray of"),
    ("Promise", Kind::Function, "all allSettled any race resolve reject withResolvers"),
    ("Number", Kind::Function, "isInteger isFinite isNaN parseFloat parseInt"),
    ("Number", Kind::Constant, "MAX_SAFE_INTEGER MIN_SAFE_INTEGER EPSILON MAX_VALUE"),
    ("document", Kind::Function, "getElementById querySelector querySelectorAll createElement addEventListener"),
    ("document", Kind::Property, "body head title documentElement"),
];
const JAVASCRIPT_METHODS: &str = "length push pop shift unshift slice splice map filter reduce forEach find findIndex findLast includes indexOf join concat some every sort toSorted reverse flat flatMap keys values entries at then catch finally toString split trim trimStart trimEnd replace replaceAll startsWith endsWith toUpperCase toLowerCase padStart padEnd charAt substring addEventListener removeEventListener get set has delete clear size";

const RUST: &[Names] = &[
    (Kind::Keyword, "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while"),
    (Kind::Type, "Option Result Vec String Box Rc Arc RefCell Cell Mutex RwLock HashMap HashSet BTreeMap BTreeSet VecDeque i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize f32 f64 bool char str"),
    (Kind::Constant, "Some None Ok Err"),
    (Kind::Snippet, "println! print! eprintln! format! vec! assert! assert_eq! assert_ne! panic! todo! unimplemented! unreachable! matches! write! writeln! dbg!"),
];
const RUST_MEMBERS: &[(&str, Kind, &str)] = &[
    ("std", Kind::Module, "collections fs io env thread sync time fmt path process mem cmp iter ops str string vec rc cell net error"),
    ("collections", Kind::Type, "HashMap HashSet BTreeMap BTreeSet VecDeque BinaryHeap"),
    ("sync", Kind::Type, "Arc Mutex RwLock Condvar OnceLock LazyLock mpsc atomic"),
    ("Vec", Kind::Function, "new with_capacity from"),
    ("String", Kind::Function, "new from with_capacity from_utf8 from_utf8_lossy"),
    ("HashMap", Kind::Function, "new with_capacity from"),
    ("Box", Kind::Function, "new"),
    ("Arc", Kind::Function, "new clone"),
    ("Rc", Kind::Function, "new clone"),
    ("thread", Kind::Function, "spawn sleep scope current"),
    ("fs", Kind::Function, "read read_to_string write create_dir_all remove_file read_dir metadata copy rename"),
];
const RUST_METHODS: &str = "unwrap expect iter into_iter iter_mut map filter filter_map collect clone to_string to_owned as_str as_ref as_mut len is_empty push pop insert remove get get_mut contains first last sort sort_by sort_by_key join split trim chars bytes lines enumerate zip rev take skip fold sum count any all find position ok err ok_or unwrap_or unwrap_or_else unwrap_or_default and_then is_some is_none is_ok is_err borrow borrow_mut lock await entry or_insert or_default extend retain drain";

/// A suggestion the plugin knows of itself.
pub type Known = (&'static str, Kind);

fn names(list: &'static [Names]) -> impl Iterator<Item = Known> {
    list.iter().flat_map(|(kind, words)| words.split_whitespace().map(move |word| (word, *kind)))
}

fn of(kind: Kind, words: &'static str) -> impl Iterator<Item = Known> {
    words.split_whitespace().map(move |word| (word, kind))
}

/// What may start anywhere in a language: keywords and globals.
pub fn globals(language: Language) -> Vec<Known> {
    match language {
        Language::Luau => names(LUAU).collect(),
        Language::C => of(Kind::Keyword, C_KEYWORDS).chain(of(Kind::Function, C_FUNCTIONS)).chain(of(Kind::Type, C_TYPES)).collect(),
        Language::Cpp => of(Kind::Keyword, CPP_KEYWORDS)
            .chain(of(Kind::Function, C_FUNCTIONS))
            .chain(of(Kind::Type, C_TYPES))
            .chain(std::iter::once(("std", Kind::Module)))
            .collect(),
        Language::Python => names(PYTHON).collect(),
        Language::JavaScript => names(JAVASCRIPT).collect(),
        Language::TypeScript => names(JAVASCRIPT).chain(of(Kind::Keyword, TYPESCRIPT_KEYWORDS)).collect(),
        Language::Rust => names(RUST).collect(),
        Language::Other => Vec::new(),
    }
}

fn members_of(table: &'static [(&str, Kind, &str)], object: &str) -> Vec<Known> {
    table.iter().filter(|(owner, _, _)| *owner == object).flat_map(|(_, kind, words)| of(*kind, words)).collect()
}

/// What follows `object` and `separator` (`.`, `:`, `::` or `->`), or,
/// with no object the plugin knows, what follows any value there.
pub fn members(language: Language, object: &str, separator: &str) -> Vec<Known> {
    match (language, separator) {
        (Language::Luau, ".") => {
            let known = members_of(LUAU_MEMBERS, object);
            if known.is_empty() { names(LUAU_PROPERTIES).collect() } else { known }
        }
        (Language::Luau, ":") => of(Kind::Method, LUAU_METHODS).collect(),
        (Language::Cpp, "::") if object == "std" => names(STD).collect(),
        (Language::C | Language::Cpp, "." | "->") => of(Kind::Method, CPP_METHODS).collect(),
        (Language::Python, ".") => {
            let known = members_of(PYTHON_MEMBERS, object);
            if known.is_empty() { of(Kind::Method, PYTHON_METHODS).collect() } else { known }
        }
        (Language::JavaScript | Language::TypeScript, ".") => {
            let known = members_of(JAVASCRIPT_MEMBERS, object);
            if known.is_empty() { of(Kind::Method, JAVASCRIPT_METHODS).collect() } else { known }
        }
        (Language::Rust, "::") => members_of(RUST_MEMBERS, object),
        (Language::Rust, ".") => of(Kind::Method, RUST_METHODS).collect(),
        _ => Vec::new(),
    }
}

/// Headers `#include <` may name.
pub fn headers(language: Language) -> Vec<Known> {
    match language {
        Language::C => of(Kind::Module, C_HEADERS).collect(),
        Language::Cpp => of(Kind::Module, CPP_HEADERS).chain(of(Kind::Module, C_HEADERS)).collect(),
        _ => Vec::new(),
    }
}

pub fn services() -> Vec<Known> {
    of(Kind::Service, ROBLOX_SERVICES).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_have_their_words() {
        assert!(globals(Language::Luau).contains(&("workspace", Kind::Variable)));
        assert!(globals(Language::Cpp).contains(&("constexpr", Kind::Keyword)));
        assert!(members(Language::Luau, "math", ".").contains(&("clamp", Kind::Function)));
        assert!(members(Language::Luau, "part", ".").contains(&("Touched", Kind::Event)));
        assert!(members(Language::Luau, "game", ":").contains(&("GetService", Kind::Method)));
        assert!(members(Language::Cpp, "std", "::").contains(&("vector", Kind::Type)));
        assert!(members(Language::Rust, "std", "::").contains(&("collections", Kind::Module)));
        assert!(services().contains(&("ReplicatedStorage", Kind::Service)));
        assert!(headers(Language::Cpp).contains(&("iostream", Kind::Module)));
        assert!(globals(Language::Other).is_empty());
    }
}
