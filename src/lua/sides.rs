//! The methods one side of a game refuses: a server's on a client, a client's on a server ([`REFUSALS`]).
//!
//! Measured in a 0.747 playing client and its server (Roblox, script identity 2): every method data/reflection.json lets a game
//! script call but Instance's, 1,257 of 1,372 reached on a client and 1,248 on a server, with arguments their casts take, and each
//! refused one again with other values its casts take, with fewer arguments and in a thread that cannot yield, twice
//! (tools/parity/probes/side_refusals.luau). A 0.748 client and server raise the same. Data store and messaging calls were measured in
//! sessions without stores of the simulation's own.
//!
//! - A refusal comes once self and the arguments are checked (lua/arguments.rs), before anything else the method looks at but for the
//!   few checks of its own that a rule here lists before it, and before a yielding method asks whether its thread can yield: the call
//!   raises at once. The text has no position.
//! - Each has words of its own, some another method's (RecommendationService:LogActionEvent's names LogImpressionEvent).
//! - A few log a line and go on instead ([`Outcome::Answers`]), or log one and raise ([`Outcome::Logs`]).
//!
//! Only a playing side refuses: Studio's edit DataModel is both sides at once, so an edit run (`--mode edit`) takes every call as
//! before. The emulated methods that refuse a side themselves are not here: the remotes, PhysicsService, the network owners,
//! TeleportService:TeleportAsync and ReserveServer, MemoryStoreService, DataStoreService's constructors (after their names),
//! ContextActionService, the text filters. A behaviour of the engine for a method that is gets its calls checked by it
//! ([`super::arguments::is_checked_stand_in`]); a host layer's takes its calls as they come.

use mlua::prelude::*;

use super::{Args, Flow, Ret, convert, none, raise, values};
use crate::{Engine, K, NameId};

/// The side of a game a run's scripts are on; none in an edit run, which is both
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Side {
    Client,
    Server,
}

impl Side {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Server => "server",
        }
    }
}

pub(crate) fn side(engine: &Engine) -> Option<Side> {
    if engine.options.edit_mode() {
        None
    } else if engine.options.server() {
        Some(Side::Server)
    } else {
        Some(Side::Client)
    }
}

/// Where a rule holds
#[derive(Clone, Copy, Debug, PartialEq)]
enum On {
    Client,
    Server,
    Both,
}

/// Which calls a rule refuses; arguments are counted from 1
#[derive(Clone, Copy, Debug)]
enum When {
    Always,
    /// The argument is given
    Given(usize),
    /// The argument is left out, or nil
    Missing(usize),
    /// The argument is no instance of HumanoidDescription (null, another class's)
    NoDescription(usize),
    /// The argument is an instance other than the local player
    NotLocalPlayer(usize),
    /// The argument is the user id of another than the local player
    NotLocalUser(usize),
    /// One of the arguments is the user id of no player in the game
    NoneOfThem(&'static [usize]),
    /// The argument is 0 or less
    NotPositive(usize),
    /// The argument is text longer than so many bytes
    Longer(usize, usize),
    /// The argument is an empty list
    Empty(usize),
    /// The argument is a list of more than so many
    More(usize, usize),
    /// The argument is a table with something in it
    Filled(usize),
    /// The argument is the item of its enum with this name
    Item(usize, &'static str),
    /// The argument is another item than the one with this name
    NotItem(usize, &'static str),
}

/// What a refused call does
#[derive(Clone, Copy, Debug)]
enum Outcome {
    Raises(&'static str),
    /// Raises likewise, an error the engine throws: what it costs a client past [`crate::cost::RAISED`], in microseconds
    Throws(f64, &'static str),
    /// Logs the first line (MessageError), then raises the second, at what that costs as [`Outcome::Throws`] does
    Logs(f64, &'static str, &'static str),
    /// Logs a line (of an Output kind) and answers, or returns nothing, at what that costs a client, in microseconds
    Answers(f64, &'static str, &'static str, Option<bool>),
}
use Outcome::{Answers, Logs, Raises, Throws};
use When::Always;

/// A method and its rules in a client's order: the first that holds is what the call does.
type Refusal = (&'static str, &'static str, &'static [(On, When, Outcome)]);

macro_rules! client {
    ($outcome:expr) => {
        &[(On::Client, Always, $outcome)]
    };
}
macro_rules! server {
    ($outcome:expr) => {
        &[(On::Server, Always, $outcome)]
    };
}

const NO_DESCRIPTION: Outcome = Raises("HumanoidDescription must not be nil");
const CLIENT_ONLY: Outcome = Raises("This method can only be called on the client");

/// Sorted by class and method
const REFUSALS: &[Refusal] = &[
    ("AdService", "GetAdAvailabilityNowAsync", server!(Throws(25.0, "Local player is not available"))),
    ("AdService", "GetCampaignEligibilityAsync", &[
        (On::Both, When::Longer(1, 36), Throws(71.0, "Campaign ID should not be longer than 36 characters")),
        (On::Server, When::Missing(2), Throws(71.0, "GetCampaignEligibilityAsync must be called with a valid player on the server")),
    ]),
    ("AdService", "RegisterAdOpportunityAsync", server!(Throws(15.0, "RegisterAdOpportunityAsync can only be called from the client."))),
    ("AdService", "RegisterDisclosureButton", server!(Throws(53.0, "RegisterDisclosureButton may only be called on the client"))),
    ("AdService", "RegisterImpressionSource", server!(Throws(55.0, "RegisterImpressionSource may only be called on the client"))),
    ("AnalyticsService", "GetPlayerSegmentsAsync", client!(Throws(33.0, "AnalyticsService:GetPlayerSegmentsAsync can only be called on the server"))),
    ("AssetService", "CreatePlaceAsync", client!(Raises("CreatePlaceAsync can only be called from a server script, aborting create function"))),
    ("AssetService", "LoadAssetAsync", client!(Raises("LoadAssetAsync cannot be used to load assets from the client"))),
    ("AssetService", "PromptCreatePlatformContentAsync", client!(Raises("AssetService::PromptCreatePlatformContentAsync can only be called from a server script."))),
    ("AudioPlayer", "Play", &[(On::Server, When::Given(1), Raises("AudioPlayer:Play(atTime) cannot be used on the server"))]),
    ("AudioPlayer", "Stop", &[(On::Server, When::Given(1), Raises("AudioPlayer:Stop(atTime) cannot be used on the server"))]),
    ("AvatarCreationService", "AutoSetupAvatarAsync", client!(Raises("AvatarCreationService::AutoSetupAvatarAsync can only be called on the server"))),
    ("AvatarCreationService", "LoadAvatar2DPreviewAsync", server!(Raises("AvatarCreationService:LoadAvatarPreviewImageAsync should only be called on the client."))),
    ("AvatarCreationService", "PromptCreateAvatarAssetAsync", client!(Raises("AvatarCreationService::PromptCreateAvatarAssetAsync - Can Only be Called on the Server."))),
    ("AvatarCreationService", "PromptCreateAvatarAsync", client!(Raises("AvatarCreationService::PromptCreateAvatarAsync - Can Only be Called on the Server."))),
    ("AvatarCreationService", "PromptCreateMakeupAsync", client!(Raises("AvatarCreationService::PromptCreateMakeupAsync - Can Only be Called on the Server."))),
    ("AvatarCreationService", "PromptSelectAvatarGenerationImageAsync", client!(Throws(15.0, "ServerOnly: Method can only be called on the server"))),
    ("AvatarCreationService", "ValidateUGCAccessoryAsync", client!(Raises("AvatarCreationService::ValidateUGCAccessoryAsync - Can Only be Called on the Server."))),
    ("AvatarCreationService", "ValidateUGCBodyPartAsync", client!(Raises("AvatarCreationService::ValidateUGCBodyPartAsync - Can Only be Called on the Server."))),
    ("AvatarCreationService", "ValidateUGCFullBodyAsync", client!(Raises("AvatarCreationService::ValidateUGCFullBodyAsync - Can Only be Called on the Server."))),
    ("AvatarEditorService", "GetFavorite", server!(CLIENT_ONLY)),
    ("AvatarEditorService", "GetFavoriteAsync", server!(CLIENT_ONLY)),
    ("AvatarEditorService", "GetInventory", server!(CLIENT_ONLY)),
    ("AvatarEditorService", "GetInventoryAsync", server!(CLIENT_ONLY)),
    ("AvatarEditorService", "GetOutfits", server!(CLIENT_ONLY)),
    ("AvatarEditorService", "GetOutfitsAsync", server!(CLIENT_ONLY)),
    ("AvatarEditorService", "PromptAllowInventoryReadAccess", server!(Throws(10.5, "PromptAllowInventoryReadAccess can only be called on the client"))),
    ("AvatarEditorService", "PromptCreateOutfit", &[
        (On::Both, When::NoDescription(1), NO_DESCRIPTION),
        (On::Both, When::Filled(3), Raises("PromptCreateOutfit: outfitOptions and outfitType arguments are not supported yet.")),
        (On::Both, When::Given(4), Raises("PromptCreateOutfit: outfitOptions and outfitType arguments are not supported yet.")),
        (On::Server, Always, Throws(10.5, "PromptCreateOutfit can only be called on the client")),
    ]),
    ("AvatarEditorService", "PromptDeleteOutfit", server!(Throws(10.5, "PromptDeleteOutfit can only be called on the client"))),
    ("AvatarEditorService", "PromptRenameOutfit", server!(Throws(10.5, "PromptRenameOutfit can only be called on the client"))),
    ("AvatarEditorService", "PromptSaveAvatar", &[
        (On::Both, When::NoDescription(1), NO_DESCRIPTION),
        (On::Server, Always, Throws(10.5, "PromptSaveAvatar can only be called on the client")),
    ]),
    ("AvatarEditorService", "PromptSetFavorite", server!(Throws(10.5, "PromptSetFavorite can only be called on the client"))),
    ("AvatarEditorService", "PromptUpdateOutfit", &[
        (On::Both, When::NoDescription(2), NO_DESCRIPTION),
        (On::Server, Always, Throws(10.5, "PromptUpdateOutfit can only be called on the client")),
    ]),
    ("BadgeService", "AwardBadge", client!(Answers(48.0, "warn", "Sorry, badges can only be awarded by Roblox game servers", Some(false)))),
    ("BadgeService", "AwardBadgeAsync", client!(Answers(48.0, "warn", "Sorry, badges can only be awarded by Roblox game servers", Some(false)))),
    ("BadgeService", "IsDisabled", client!(Answers(1.3, "warn", "Sorry, badges can only be tested if they are disabled on Roblox game servers", Some(true)))),
    ("CaptureService", "CaptureScreenshot", server!(Raises("CaptureScreenshot can only be called on the client"))),
    ("CaptureService", "PromptCaptureGalleryPermissionAsync", server!(Throws(15.0, "PromptCaptureGalleryPermissionAsync can only be called on the client"))),
    ("CaptureService", "PromptSaveCapturesToGallery", server!(Raises("PromptSaveCapturesToGallery can only be called on the client"))),
    ("CaptureService", "PromptShareCapture", server!(Raises("PromptShareCapture can only be called on the client"))),
    ("CaptureService", "TakeScreenshotCaptureAsync", server!(Raises("TakeScreenshotCaptureAsync can only be called on the client"))),
    ("Chat", "CanUserChatAsync", &[
        (On::Client, When::NotLocalUser(1), Raises("Must only be called for the local user from local scripts")),
        (On::Server, When::NoneOfThem(&[1]), Raises("The user must be connected to the current server")),
    ]),
    ("Chat", "CanUsersChatAsync", &[
        (On::Client, Always, Raises("Must only be called from server scripts")),
        (On::Server, When::NoneOfThem(&[1, 2]), Raises("Both users must be connected to the current server")),
    ]),
    ("Chat", "RegisterChatCallback", &[
        (On::Client, When::Item(1, "OnServerReceivingMessage"), Raises("Chat server callbacks can only be set from a server script.")),
        (On::Server, When::NotItem(1, "OnServerReceivingMessage"), Raises("Chat client callbacks can only be set from a local script.")),
    ]),
    ("Chat", "SetBubbleChatSettings", server!(Raises("SetBubbleChatSettings can only be called from the client"))),
    ("ConfigService", "ClearTestingValue", client!(Answers(16.1, "error", "ConfigService: Clear testing value can only be called from the server.", None))),
    ("ConfigService", "GetConfigAsync", client!(Throws(16.0, "ConfigService is only available in the game server."))),
    ("ConfigService", "GetConfigForPlayerAsync", client!(Throws(16.0, "ConfigService is only available in the game server."))),
    ("ConfigService", "SetTestingValue", client!(Answers(16.1, "error", "ConfigService: Set testing value can only be called from the server.", None))),
    ("DataModel", "BindToClose", client!(Raises("BindToClose can only be called on the server."))),
    ("DataStoreService", "ListDataStoresAsync", client!(Raises("DataStore can't be accessed from client"))),
    ("ExperienceNotificationService", "CanPromptOptInAsync", server!(Raises("ExperienceNotificationService:CanPromptOptInAsync can only be executed by a local script"))),
    ("ExperienceNotificationService", "PromptOptIn", server!(Raises("ExperienceNotificationService:PromptOptIn can only be executed by a local script"))),
    ("GenerationService", "GenerateMeshAsync", client!(Raises("Mesh generation should only be called from the server."))),
    ("GenerationService", "GenerateModelAsync", client!(Raises("Model generation should only be called from the server."))),
    ("GenerationService", "LoadGeneratedMeshAsync", server!(Raises("loadGeneratedMeshAsync can currently only be called from the client"))),
    ("GroupService", "PromptJoinAsync", &[
        (On::Both, When::NotPositive(1), Raises("GroupService:PromptJoinAsync: argument is not a valid groupId")),
        (On::Server, Always, Raises("GroupService:PromptJoinAsync: Must be called on the client.")),
    ]),
    ("InsertService", "LoadAsset", client!(Raises("InsertService cannot be used to load assets from the client"))),
    ("InsertService", "LoadAssetVersion", client!(Raises("InsertService cannot be used to load assets from the client"))),
    ("InsertService", "loadAsset", client!(Raises("InsertService cannot be used to load assets from the client"))),
    ("MarketplaceService", "BindReceiptHandler", client!(Raises("BindReceiptHandler can only be called from the server"))),
    ("MarketplaceService", "GetRobloxSubscriptionDetailsAsync", client!(Raises("Can only call GetRobloxSubscriptionDetailsAsync from Script with RunContext = Server"))),
    ("MarketplaceService", "GetSubscriptionProductInfoAsync", server!(Raises("Can only call GetSubscriptionProductInfoAsync from Script with RunContext = Client"))),
    ("MarketplaceService", "PromptRobuxTransferAsync", &[
        (On::Both, When::NotPositive(2), Throws(42.0, "receiverUserId must be a positive integer")),
        (On::Both, When::NotPositive(3), Throws(42.0, "amount must be a positive integer")),
        (On::Client, Always, Throws(42.0, "Can only call PromptRobuxTransferAsync from Script with RunContext = Server")),
    ]),
    ("MarketplaceService", "RecommendTopProductsAsync", server!(Raises("MarketplaceService:RecommendTopProductsAsync() Cannot be called from the Server."))),
    ("MessagingService", "PublishAsync", client!(Raises("MessagingService can only be executed by game server"))),
    ("MessagingService", "SubscribeAsync", client!(Raises("MessagingService can only be executed by game server"))),
    ("ModerationService", "BindReviewableContentEventProcessor", client!(Raises("BindReviewableContentEventProcessor() may only be called on the server"))),
    ("ModerationService", "CreateReviewableContentAsync", client!(Raises("CreateReviewableContentAsync() can only be called on the server"))),
    ("OpenCloudService", "InvokeAsync", client!(Raises("InvokeAsync should only be called from the server."))),
    ("PlayerGui", "GetTopbarTransparency", server!(Raises("PlayerGui:GetTopbarTransparency should only be accessed from a local script."))),
    ("PlayerGui", "SetTopbarTransparency", server!(Raises("PlayerGui:SetTopbarTransparency can only be set from a local script."))),
    ("PlayerViewService", "GetDeviceCameraCFrame", server!(Raises("GetDeviceCameraCFrame must be called from the client"))),
    ("Players", "BanAsync", client!(Throws(17.0, "BanAsync() can only be called on the server"))),
    ("Players", "GetBanHistoryAsync", client!(Throws(46.0, "GetBanHistoryAsync() can only be called on the server"))),
    ("Players", "UnbanAsync", client!(Throws(17.0, "UnbanAsync() can only be called on the server"))),
    ("PolicyService", "CanViewBrandProjectAsync", client!(Raises("PolicyService:CanViewBrandProjectAsync can only be called on the server"))),
    ("RecommendationService", "GetRecommendationItemAsync", client!(Raises("GetRecommendationItemAsync must run as Server Script."))),
    ("RecommendationService", "LogActionEvent", server!(Raises("LogImpressionEvent should only be called with Client Run Context"))),
    ("RecommendationService", "LogImpressionEvent", server!(Raises("LogImpressionEvent should only be called with Client Run Context"))),
    ("RecommendationService", "LogPreferenceEvent", server!(Raises("LogPreferenceEvent should only be called with Client Run Context"))),
    ("RecommendationService", "RegisterItemAsync", client!(Raises("RegisterItemAsync must run as Server Script."))),
    ("RecommendationService", "UpdateItemAsync", client!(Raises("UpdateItemAsync must run as Server Script."))),
    ("SocialService", "CanSendCallInviteAsync", &[
        (On::Client, When::NotLocalPlayer(1), Raises("SocialService:CanSendCallInviteAsync Must prompt the LocalPlayer when called from a local script.")),
    ]),
    ("SocialService", "CanSendGameInviteAsync", &[
        (On::Client, When::NotLocalPlayer(1), Raises("SocialService:CanSendGameInviteAsync Must prompt the LocalPlayer when called from a local script.")),
        (On::Server, Always, Raises("SocialService:CanSendGameInviteAsync Must be called from a local script.")),
    ]),
    ("SocialService", "GetPartyAsync", client!(Raises("SocialService:GetPartyAsync Must be called from a server script."))),
    ("SocialService", "GetPlayersByPartyId", client!(Raises("SocialService:GetPlayersByPartyId Must be called from a server script."))),
    ("SocialService", "GetUpcomingExperienceEventsAsync", server!(Raises("SocialService:GetUpcomingExperienceEventsAsync must be called on the client."))),
    ("SocialService", "PromptLinkSharing", client!(Raises("SocialService:PromptLinkSharing can only be called from script with Server RunContext"))),
    ("SocialService", "PromptLinkSharingAsync", client!(Raises("SocialService:PromptLinkSharing can only be called from script with Server RunContext"))),
    ("SoundService", "PlayLocalSound", server!(Raises("SoundService:PlayLocalSound only works on a client."))),
    ("StudioTestService", "AddPlayers", &[(On::Both, Always, Raises("AddPlayers: can only be called from the server DataModel of a running Studio test session"))]),
    ("StudioTestService", "CanLeaveTest", server!(Raises("CanLeaveTest/LeaveTest: can only be called from the client DataModel of a running Studio test session"))),
    ("StudioTestService", "LeaveTest", &[(On::Both, Always, Raises("CanLeaveTest/LeaveTest: can only be called from the client DataModel of a running Studio test session"))]),
    ("TeleportService", "GetPlayerPlaceInstanceAsync", client!(Throws(32.0, "TeleportService::GetPlayerPlaceInstanceAsync can only be called from the server."))),
    ("TeleportService", "PromptExperienceDetailsAsync", server!(Raises("TeleportService::PromptExperienceDetailsAsync can only be called on the client"))),
    ("TeleportService", "TeleportPartyAsync", client!(Throws(34.0, "TeleportPartyAsync must be called from a Server"))),
    ("TeleportService", "TeleportToPrivateServer", &[(
        On::Client,
        Always,
        Logs(0.9, "TeleportService::TeleportToPrivateServer can only be called from the server", "TeleportToPrivateServer can only be called from the server"),
    )]),
    ("TextChatService", "CanUserChatAsync", &[
        (On::Client, When::NotLocalUser(1), Throws(32.5, "Must only be called for the local user from local scripts")),
        (On::Server, When::NoneOfThem(&[1]), Throws(32.5, "The user must be connected to the current server")),
    ]),
    ("TextChatService", "CanUsersChatAsync", &[
        (On::Client, Always, Throws(61.5, "Must only be called from server scripts")),
        (On::Server, When::NoneOfThem(&[1, 2]), Throws(61.5, "Both users must be connected to the current server")),
    ]),
    ("TextChatService", "CanUsersDirectChatAsync", &[
        (On::Both, When::Empty(2), Throws(32.0, "At least one user ID must be provided")),
        (On::Both, When::More(2, 50), Throws(32.0, "The number of provided user IDs exceeds the maximum allowed")),
        (On::Client, Always, Throws(32.0, "This method can only be called on the server")),
        (On::Server, When::NoneOfThem(&[1]), Throws(32.0, "Requester must be in the server")),
    ]),
    ("UserInputService", "GetDeviceAcceleration", server!(Raises("GetDeviceAcceleration data can only be used from local scripts"))),
    ("UserInputService", "GetDeviceGravity", server!(Raises("GetDeviceGravity data can only be used from local scripts"))),
    ("UserInputService", "GetDeviceRotation", server!(Raises("GetDeviceRotation data can only be used from local scripts"))),
    ("UserService", "GetUserFromGlobalUserIdAsync", client!(Raises("UserService: GetUserFromGlobalUserIdAsync can only be called from the server"))),
];

/// What the run's side does with calls of method `name` of `class` (the class that declares it); none where it takes them all
pub(crate) struct Refused(Box<[(When, Outcome)]>);

impl Refused {
    /// Raises what a call with `args` (self first) raises there, once its arguments are checked
    pub(crate) fn check(&self, lua: &Lua, engine: &Engine, args: &Args, yields: bool) -> Result<(), Flow> {
        let Some(outcome) = self.outcome(lua, engine, args) else { return Ok(()) };
        let (price, text) = match outcome {
            Answers(..) => return Ok(()),
            Raises(text) => (if yields { crate::cost::SIDE_REFUSED_YIELDING } else { 0.0 }, text),
            Throws(microseconds, text) => (microseconds * 1e-6, text),
            Logs(microseconds, line, text) => {
                engine.output_error_with_script(line.into(), None, None, false);
                (microseconds * 1e-6, text)
            }
        };
        super::cfunction::charge_error_work(engine, price);
        raise(text)
    }

    /// What a call with `args` that [`Self::check`] let through answers instead of running, the line it logs logged
    pub(crate) fn answer(&self, lua: &Lua, engine: &Engine, args: &Args) -> Option<Ret> {
        let Some(Answers(microseconds, kind, line, answer)) = self.outcome(lua, engine, args) else { return None };
        super::cfunction::charge_error_work(engine, microseconds * 1e-6);
        if kind == "error" {
            engine.output_error_with_script(line.into(), None, None, false);
        } else {
            engine.output(kind, line, None);
        }
        Some(Ok(match answer {
            Some(answer) => values([LuaValue::Boolean(answer)]),
            None => none(),
        }))
    }

    fn outcome(&self, lua: &Lua, engine: &Engine, args: &Args) -> Option<Outcome> {
        self.0.iter().find(|(when, _)| when.holds(lua, engine, args)).map(|&(_, outcome)| outcome)
    }
}

/// The refusal of method `method` of class `class` (the one that declares it) on the run's side
pub(crate) fn refused(engine: &Engine, class: &str, method: &str) -> Option<Refused> {
    let side = side(engine)?;
    let at = REFUSALS.binary_search_by(|&(a, b, _)| (a, b).cmp(&(class, method))).ok()?;
    let rules: Box<[(When, Outcome)]> = REFUSALS[at]
        .2
        .iter()
        .filter(|(on, ..)| match on {
            On::Client => side == Side::Client,
            On::Server => side == Side::Server,
            On::Both => true,
        })
        .map(|&(_, when, outcome)| (when, outcome))
        .collect();
    (!rules.is_empty()).then_some(Refused(rules))
}

/// The refused methods, whose behaviours have their arguments checked for them ([`super::arguments::is_checked_stand_in`])
pub(crate) fn methods() -> impl Iterator<Item = (&'static str, &'static str)> {
    REFUSALS.iter().map(|&(class, method, _)| (class, method))
}

impl When {
    fn holds(self, lua: &Lua, engine: &Engine, args: &Args) -> bool {
        match self {
            Always => true,
            Self::Given(index) => !args.get(index).is_nil(),
            Self::Missing(index) => args.get(index).is_nil(),
            Self::NoDescription(index) => {
                let class = args.instance(index).and_then(|id| engine.state.borrow().dom.get(id).map(|instance| instance.class));
                class.is_none_or(|class| !engine.reflection.is_a(class, "HumanoidDescription"))
            }
            Self::NotLocalPlayer(index) => args.instance(index) != engine.world().local_player,
            Self::NotLocalUser(index) => {
                let Some(player) = engine.world().local_player else { return true };
                engine.state.borrow().dom.number(player, K::UserId as NameId) != whole(engine, args, index)
            }
            Self::NoneOfThem(indices) => {
                indices.iter().any(|&index| !whole(engine, args, index).is_some_and(|user| crate::services::connected(engine, user)))
            }
            Self::NotPositive(index) => whole(engine, args, index).is_some_and(|number| number <= 0.0),
            Self::Longer(index, most) => args.string(index).is_some_and(|text| text.as_bytes().len() > most),
            Self::Empty(index) => matches!(args.get(index), LuaValue::Table(list) if list.raw_len() == 0),
            Self::More(index, most) => matches!(args.get(index), LuaValue::Table(list) if list.raw_len() > most),
            Self::Filled(index) => matches!(args.get(index), LuaValue::Table(table) if !table.is_empty()),
            Self::Item(index, name) => item(lua, engine, args, index, name) == Some(true),
            Self::NotItem(index, name) => item(lua, engine, args, index, name) == Some(false),
        }
    }
}

/// An argument that was cast to a whole number, or the user id a User is taken for
fn whole(engine: &Engine, args: &Args, index: usize) -> Option<f64> {
    if let Some(user) = super::users::of(args.get(index)) {
        return Some(user.user_id() as f64);
    }
    convert::int64_argument(engine, args.get(index), index).ok().map(|number| number as f64)
}

/// Whether a ChatCallbackType argument is the item `name`
fn item(lua: &Lua, engine: &Engine, args: &Args, index: usize, name: &str) -> Option<bool> {
    let id = engine.reflection.enum_id("ChatCallbackType")?;
    let given = convert::coerce_enum_arg(lua, engine, id, args.get(index))?;
    Some(engine.reflection.enum_item("ChatCallbackType", name) == Some(given))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, RunContext, lua::arguments::METHOD_ARGUMENTS};

    fn engine(options: Options) -> std::rc::Rc<Engine> {
        Engine::new(options).unwrap()
    }

    fn client() -> Options {
        Options { mode: "play".into(), ..Options::default() }
    }

    fn server() -> Options {
        Options { mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }
    }

    /// The table is sorted by its lookup's key, and each of its methods is one src/lua/method_arguments.rs lists, with the arguments its
    /// rules look at
    #[test]
    fn refusals_are_sorted_and_name_methods_a_script_may_call() {
        for pair in REFUSALS.windows(2) {
            assert!((pair[0].0, pair[0].1) < (pair[1].0, pair[1].1), "{}.{} is out of order", pair[1].0, pair[1].1);
        }
        for &(class, method, rules) in REFUSALS {
            let at = METHOD_ARGUMENTS.binary_search_by(|&(a, b, ..)| (a, b).cmp(&(class, method))).unwrap_or_else(|_| panic!("{class}.{method} is no method a script may call"));
            let count = METHOD_ARGUMENTS[at].2.split_whitespace().filter(|&word| word != "yields").count();
            for (_, when, _) in rules {
                let last = match *when {
                    Always => 0,
                    When::NoneOfThem(list) => *list.iter().max().unwrap(),
                    When::Given(index) | When::Missing(index) | When::NoDescription(index) | When::NotLocalPlayer(index) | When::NotLocalUser(index) => index,
                    When::NotPositive(index) | When::Longer(index, _) | When::Empty(index) | When::More(index, _) | When::Filled(index) => index,
                    When::Item(index, name) | When::NotItem(index, name) => {
                        assert!(METHOD_ARGUMENTS[at].2.split_whitespace().nth(index - 1) == Some("Enum.ChatCallbackType"), "{class}.{method}: {name}");
                        index
                    }
                };
                assert!(last <= count, "{class}.{method} has {count} parameters");
            }
        }
    }

    /// A method whose calls are answered with a line has no behaviour on that side: only an unemulated method's call is answered
    #[test]
    fn answered_methods_have_no_behaviour_of_their_own() {
        for options in [client(), server()] {
            let engine = engine(options);
            crate::lua::start(&Lua::new(), &engine).unwrap();
            for &(class, method, _) in REFUSALS {
                let refused = refused(&engine, class, method);
                if refused.is_some_and(|refused| refused.0.iter().any(|(_, outcome)| matches!(outcome, Answers(..)))) {
                    let (class, method) = (engine.class_id(class).unwrap(), engine.reflection.name_id(method).unwrap());
                    assert!(engine.behaviors.borrow().find_method(&engine.reflection, class, method).is_none());
                }
            }
        }
    }

    /// Only a playing side refuses: an edit run, whatever its context, is both
    #[test]
    fn an_edit_run_has_no_side() {
        assert!(side(&engine(client())) == Some(Side::Client) && side(&engine(server())) == Some(Side::Server));
        for run_context in [RunContext::Client, RunContext::Edit] {
            let engine = engine(Options { run_context, ..Options::default() });
            assert!(side(&engine).is_none() && refused(&engine, "DataModel", "BindToClose").is_none());
        }
    }
}
