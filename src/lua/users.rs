//! User: a user of a domain (an experience, an OAuth application) as scripts hold one, and what a method's "User" argument takes.
//! Measured in Roblox 0.747 and 0.748, a playing client and a server alike (tools/parity/probes/user_values.luau,
//! loopback/user_remotes.luau; a place with no GameId and one with), and in a solo playtest of an unpublished place in Studio 0.748,
//! signed in, which prints the probe's lines but for one: `User.fromId(id)`, below.
//!
//! - The `User` library is a frozen table of `fromId` and `fromString`. `User.fromId(domainUserId)` makes a user of this experience
//!   (game.GameId, 0 in an unpublished place: the playtest's; a sim session, which no place was set for, raises `User: universe ID is
//!   not set`), `User.fromId(domainUserId, domainType, domainId)` one of any domain; another count of arguments raises before any is looked at. The ids are numbers or strings Luau reads as one
//!   (`invalid argument #1 to 'fromId' (number expected, got boolean)` at the calling line), cut toward zero, NaN and numbers out of
//!   int64's range -2^63; the type is an Enum.DomainType item alone (`Invalid value for enum 'DomainType'`, another enum's item
//!   `Invalid type 'Material' for enum 'DomainType'`), cast between the two ids.
//! - A User's text (tostring, `ToString`) is `U1.` and the base64 (URL alphabet, no padding) of 17 bytes: the domain type's value, the
//!   domain's id and the user's, big-endian. `User.fromString(text)` reads one back ([`parse`]).
//! - Members: `Id`, `DomainId`, `DomainType` and the method `ToString` (a new function each read); any other key `X is not a valid
//!   member of User`. Users are equal when the three are.
//! - A User also carries the user id a method takes it for, which no member shows: the id `fromId` was given (0 above
//!   [`LAST_USER_ID`]), a Player's UserId for Player.User (0 on a client in a place with no GameId, the server has it) and 0 for one
//!   read from text. A copy (a bindable's, a remote's, an Actor message's) carries it too.

use std::rc::Rc;

use mlua::prelude::*;

use super::{
    Args, Flow, convert, enum_item_value, lock_metatable, raise, raise_at_caller,
    types::{LEnumItem, charge_handle, read_only_members, unknown_member},
    typeof_value, values, wrapped,
};
use crate::{Engine, InstanceId, K, NameId};

/// The domains a User can be of: Enum.DomainType's values (1 an experience, 3 an OAuth application)
const EXPERIENCE: u8 = 1;
const OAUTH: u8 = 3;

/// The highest id a User of `fromId` is taken for as a user id (a thumbnail's address names 0 above it, 549,755,813,888 +
/// 6,999,999,999: measured in Roblox 0.747)
const LAST_USER_ID: i64 = 556_755_813_887;

const NO_PREFIX: &str = "User string is missing required prefix";

#[derive(Clone, Copy, Debug)]
pub struct LUser {
    domain: u8,
    domain_id: i64,
    id: i64,
    /// What a method's "User" argument takes the value for (the module's notes)
    user_id: i64,
}

impl LUser {
    fn same(&self, other: &LUser) -> bool {
        (self.domain, self.domain_id, self.id) == (other.domain, other.domain_id, other.id)
    }

    fn text(&self) -> String {
        let mut bytes = [0; 17];
        bytes[0] = self.domain;
        bytes[1..9].copy_from_slice(&self.domain_id.to_be_bytes());
        bytes[9..].copy_from_slice(&self.id.to_be_bytes());
        format!("U1.{}", base64::encode_config(bytes, base64::URL_SAFE_NO_PAD))
    }

    /// What a method's "User" argument takes it for
    pub fn user_id(&self) -> i64 {
        self.user_id
    }

    /// The numbers a remote sends it as (loopback/wire.rs)
    pub fn sent(&self) -> [i64; 3] {
        [self.domain_id, self.id, self.user_id]
    }
}

/// A new User value.
pub fn value(lua: &Lua, user: LUser) -> LuaResult<LuaValue> {
    let userdata = lua.create_any_userdata(user)?;
    lock_metatable(lua, &userdata)?;
    Ok(LuaValue::UserData(userdata))
}

/// The User a value is, if it is one
pub fn of(value: &LuaValue) -> Option<LUser> {
    match value {
        LuaValue::UserData(ud) => ud.borrow::<LUser>().ok().map(|user| *user),
        _ => None,
    }
}

/// Player.User: no user of the experience (id 0 of the place's GameId), its user id the player's, which a client in a place with no
/// GameId does not know
pub fn player_user(lua: &Lua, engine: &Engine, player: InstanceId) -> LuaResult<LuaValue> {
    let game_id = engine.options.profile.game.game_id() as i64;
    let known = game_id != 0 || engine.options.server();
    let user_id = if known { engine.state.borrow().dom.number(player, K::UserId as NameId).unwrap_or(0.0) as i64 } else { 0 };
    value(lua, LUser { domain: EXPERIENCE, domain_id: game_id, id: 0, user_id })
}

/// The User a text names (User.fromString), or the error: `U1.` (the text ends at a NUL), then base64 of 17 bytes in either
/// alphabet, read as a client's decoder reads it: up to the first "=", every other character skipped, and the 23 digits of 17 bytes
/// there only where a "=" ended them or the characters are no multiple of four (a client pads a text to one itself).
pub fn parse(text: &[u8]) -> Result<LUser, &'static str> {
    let text = text.split(|&byte| byte == 0).next().unwrap_or_default();
    let Some(payload) = text.strip_prefix(b"U1.").filter(|payload| !payload.is_empty()) else {
        return Err(NO_PREFIX);
    };
    let end = payload.iter().position(|&byte| byte == b'=');
    let digits = &payload[..end.unwrap_or(payload.len())];
    let mut bytes = [0u8; 17];
    let mut count = 0;
    for digit in digits.iter().filter_map(|&byte| digit(byte)) {
        let bit = count * 6;
        let spread = ((u16::from(digit) << 10) >> (bit % 8)).to_be_bytes();
        for (byte, bits) in bytes.iter_mut().skip(bit / 8).zip(spread) {
            *byte |= bits;
        }
        count += 1;
    }
    if count != 23 || (end.is_none() && digits.len() % 4 == 0) {
        return Err("User string has invalid payload length");
    }
    if !matches!(bytes[0], EXPERIENCE | OAUTH) {
        return Err("User string has invalid domain type");
    }
    let number = |at: usize| i64::from_be_bytes(bytes[at..at + 8].try_into().unwrap_or_default());
    Ok(LUser { domain: bytes[0], domain_id: number(1), id: number(9), user_id: 0 })
}

/// A base64 digit's value, in either alphabet
fn digit(byte: u8) -> Option<u8> {
    Some(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    })
}

/// A double as C's cast to int64 makes it on x86-64: toward zero, the least int64 for NaN and what is out of range
fn whole(number: f64) -> i64 {
    if number >= i64::MIN as f64 && number < -(i64::MIN as f64) { number as i64 } else { i64::MIN }
}

/// The user id a method's "User" argument at `index` (1 the first after self) is taken for, or the cast's error, without a position: a
/// User its own, a number, true (1), false (0) and the text of a whole number (convert.rs int64_argument), nothing else (`Unable to
/// cast Array to User`, `... CoordinateFrame to User`, `... null to User` for a thread, nil `Argument 1 missing or nil`). A number is cut
/// toward zero, NaN and one out of range -2^63, by a method that yields; Players:GetPlayerByUserId, which does not, rounds it as an
/// int64 argument.
pub fn argument(engine: &Engine, value: &LuaValue, index: usize, yields: bool) -> Result<i64, String> {
    match value {
        LuaValue::Number(number) if yields => Ok(whole(*number)),
        LuaValue::UserData(_) | LuaValue::Table(_) | LuaValue::Function(_) | LuaValue::Thread(_) => match of(value) {
            Some(user) => Ok(user.user_id()),
            None => Err(format!("Unable to cast {} to User", super::arguments::cast_name(engine, value))),
        },
        _ => convert::int64_argument(engine, value, index).map_err(|message| match message.strip_suffix(" to int64") {
            Some(cast) => format!("{cast} to User"),
            None => message,
        }),
    }
}

/// fromId's number argument `at`, cut toward zero
fn id_argument(lua: &Lua, engine: &Engine, args: &Args, at: usize) -> Result<i64, Flow> {
    let number = match args.get(at) {
        value @ (LuaValue::Number(_) | LuaValue::Integer(_) | LuaValue::String(_)) => lua.coerce_number(value.clone())?,
        _ => None,
    };
    match number {
        Some(number) => Ok(whole(number)),
        None => raise_at_caller(format!("invalid argument #{} to 'fromId' (number expected, got {})", at + 1, typeof_value(engine, args.get(at)))),
    }
}

/// fromId's domain type: an item of Enum.DomainType a User can be of
fn domain_argument(engine: &Engine, value: &LuaValue) -> Result<u8, Flow> {
    let item = match value {
        LuaValue::UserData(ud) => ud.borrow::<LEnumItem>().ok().map(|item| item.0),
        _ => None,
    };
    let Some(item) = item else { return raise("Invalid value for enum 'DomainType'") };
    let of = engine.reflection.enum_item_type_name(item);
    if of != "DomainType" {
        return raise(format!("Invalid type '{of}' for enum 'DomainType'"));
    }
    match engine.reflection.enum_item_info(item).value as u8 {
        EXPERIENCE => Ok(EXPERIENCE),
        OAUTH => Ok(OAUTH),
        // (0.748's Enum.DomainType.Group)
        _ => raise(format!("{} is not supported yet.", engine.reflection.enum_item_path(item))),
    }
}

/// Enum.DomainType's item of a User's domain
fn domain_value(lua: &Lua, engine: &Engine, domain: u8) -> LuaResult<LuaValue> {
    let reflection = &engine.reflection;
    let item = reflection.enum_id("DomainType").and_then(|id| reflection.enums[id as usize].by_value.get(&i64::from(domain)).copied());
    match item {
        Some(item) => enum_item_value(lua, engine, item),
        None => Ok(LuaValue::Nil),
    }
}

#[inline(never)]
pub fn register(lua: &Lua, engine: &Rc<Engine>) -> LuaResult<()> {
    // ToString, for `.` (a new C function each read) and for `:` (the __namecall's, whose self is always a User)
    let e = engine.clone();
    let to_string = super::create_boxed_fn(lua, Box::new(move |lua, args: LuaMultiValue| {
        let args = Args::new(args);
        super::encode(lua, match of(args.get(0)) {
            Some(user) => {
                charge_handle(&e, crate::cost::USER_TEXT);
                lua.create_string(user.text()).map(|text| values([LuaValue::String(text)])).map_err(Flow::from)
            }
            None if args.is_empty() => raise_at_caller("missing argument #1 to 'ToString' (User expected)"),
            None => raise_at_caller(format!("invalid argument #1 to 'ToString' (User expected, got {})", typeof_value(&e, args.get(0)))),
        })
    }))?;
    let e = engine.clone();
    let dotted = to_string.clone();
    let index = wrapped(lua, engine, "__index", move |lua, args| {
        let args = Args::new(args);
        if let (Some(user), LuaValue::String(key)) = (of(args.get(0)), args.get(1)) {
            match &*key.as_bytes() {
                b"Id" => return Ok(values([LuaValue::Number(user.id as f64)])),
                b"DomainId" => return Ok(values([LuaValue::Number(user.domain_id as f64)])),
                b"DomainType" => {
                    charge_handle(&e, crate::cost::USER_DOMAIN_TYPE);
                    return Ok(values([domain_value(lua, &e, user.domain)?]));
                }
                b"ToString" => return Ok(values([LuaValue::Function(super::cfunction::over_rust(lua, "ToString", super::cfunction::Kind::Served, dotted.clone())?)])),
                _ => {}
            }
        }
        unknown_member(&e, args.get(1), "User", false)
    })?;
    let newindex = read_only_members(lua, engine, "User", &["Id", "DomainId", "DomainType"])?;
    let e = engine.clone();
    let text = super::create_boxed_val(lua, Box::new(move |lua, this| {
        charge_handle(&e, crate::cost::USER_TEXT);
        Ok(LuaValue::String(lua.create_string(of(&this).map(|user| user.text()).unwrap_or_default())?))
    }))?;
    let e = engine.clone();
    let eq = super::create_boxed_val2(lua, Box::new(move |_, a, b| {
        charge_handle(&e, crate::cost::USER_EQ);
        Ok(LuaValue::Boolean(matches!((of(&a), of(&b)), (Some(a), Some(b)) if a.same(&b))))
    }))?;
    lua.register_userdata_type::<LUser>(|registry| {
        registry.add_meta_field("__type", "User");
        registry.add_meta_field("__index", index);
        registry.add_meta_field("__newindex", newindex);
        registry.add_meta_field("__tostring", text);
        registry.add_meta_field("__eq", eq);
    })?;
    let sample = lua.create_any_userdata(LUser { domain: EXPERIENCE, domain_id: 0, id: 0, user_id: 0 })?;
    lock_metatable(lua, &sample)?;
    let calls = lua.create_table()?;
    calls.raw_set("ToString", to_string)?;
    super::raw::set_table_namecall(lua, &sample, calls, "User", lua.create_table()?)?;

    let library = lua.create_table()?;
    let e = engine.clone();
    library.set(
        "fromId",
        wrapped(lua, engine, "fromId", move |lua, args| {
            let args = Args::new(args);
            if !matches!(args.len(), 1 | 3) {
                return raise("Invalid number of arguments. Expected either (domainUserId) or (domainUserId, domainType, domainId).");
            }
            let id = id_argument(lua, &e, &args, 0)?;
            let (domain, domain_id) = if args.len() == 3 {
                let domain = domain_argument(&e, args.get(1))?;
                (domain, id_argument(lua, &e, &args, 2)?)
            } else {
                (EXPERIENCE, e.options.profile.game.game_id() as i64)
            };
            let user_id = if id > LAST_USER_ID { 0 } else { id };
            Ok(values([value(lua, LUser { domain, domain_id, id, user_id })?]))
        })?,
    )?;
    let e = engine.clone();
    library.set(
        "fromString",
        wrapped(lua, engine, "fromString", move |lua, args| {
            let args = Args::new(args);
            // (no text, nil, reads as an empty one; a number as its text)
            let text = match args.get(0) {
                LuaValue::Nil => None,
                text @ (LuaValue::String(_) | LuaValue::Number(_) | LuaValue::Integer(_)) => lua.coerce_string(text.clone())?,
                other => return raise_at_caller(format!("invalid argument #1 to 'fromString' (string expected, got {})", typeof_value(&e, other))),
            };
            let read = parse(&text.map(|text| text.as_bytes().to_vec()).unwrap_or_default());
            if !matches!(read, Err(NO_PREFIX)) {
                charge_handle(&e, crate::cost::USER_READ);
            }
            match read {
                Ok(user) => Ok(values([value(lua, user)?])),
                Err(message) => raise(message),
            }
        })?,
    )?;
    library.set_readonly(true);
    engine.lua.borrow_mut().libraries.insert("User", library);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client's decoder (measured: explored with 23 digits of 17 bytes among other characters, cut short and too long)
    #[test]
    fn user_texts_are_read_as_a_client_reads_them() {
        let digits = "AwECAwQFBgcICQoLDA0ODxAREhMUFRYX";
        let body = &digits[..23];
        let user = parse(format!("U1.{body}").as_bytes()).unwrap();
        assert_eq!((user.domain, user.domain_id, user.id, user.user_id), (3, 0x0102030405060708, 0x090a0b0c0d0e0f10, 0));
        assert_eq!(user.text(), format!("U1.{body}"));
        // (either alphabet, the last digit's two spare bits, a "=" or a NUL and whatever follows)
        for text in ["U1.AwAAAAAAAAAFAAAAAAAAA+w", "U1.AwAAAAAAAAAFAAAAAAAAA-w", "U1.AwAAAAAAAAAFAAAAAAAAA-x=", "U1.AwAAAAAAAAAFAAAAAAAAA-w==A!", "U1.AwAAAAAAAAAFAAAAAAAAA-w\0A"] {
            assert_eq!(parse(text.as_bytes()).unwrap().text(), "U1.AwAAAAAAAAAFAAAAAAAAA-w", "{text:?}");
        }
        // any other character is skipped, but a text of a multiple of four of them with no "=" is refused
        for at in [0, 1, 4, 11, 22, 23] {
            for skipped in 0..10 {
                let text = format!("U1.{}{}{}", &body[..at], "!".repeat(skipped), &body[at..]);
                assert_eq!(parse(text.as_bytes()).is_ok(), skipped % 4 != 1, "{text}");
                assert_eq!(parse(format!("{text}=").as_bytes()).unwrap().text(), format!("U1.{body}"));
            }
        }
        let error = |text: &str| parse(text.as_bytes()).err().unwrap();
        for text in ["", "U1", "U1.", "U1.\0AwAA", "u1.AwAAAAAAAAAFAAAAAAAAAJw", "U2.AwAAAAAAAAAFAAAAAAAAAJw", " U1.AwAAAAAAAAAFAAAAAAAAAJw", "5"] {
            assert_eq!(error(text), "User string is missing required prefix", "{text:?}");
        }
        for length in (1..=32).filter(|&length| length != 23) {
            assert_eq!(error(&format!("U1.{}", &digits[..length])), "User string has invalid payload length", "{length}");
        }
        for text in ["U1.=", "U1.!", "U1.AwAAAAAAAAAF=AAAAAAAAAJw", "U1.AwAAAAAAAAAF\0AAAAAAAAAJw", "U1.AwAAAAAAAAAF.AAAAAAAAAJw"] {
            assert_eq!(error(text), "User string has invalid payload length", "{text:?}");
        }
        for text in ["U1.AAAAAAAAAAAFAAAAAAAAAJw", "U1.AgAAAAAAAAAFAAAAAAAAAJw", "U1.BAAAAAAAAAAFAAAAAAAAAJw", "U1._wAAAAAAAAAFAAAAAAAAAJw"] {
            assert_eq!(error(text), "User string has invalid domain type", "{text:?}");
        }
    }
}
