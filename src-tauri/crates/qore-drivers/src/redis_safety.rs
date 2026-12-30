// SPDX-License-Identifier: Apache-2.0

//! Redis query safety classification.
//!
//! Used to determine mutation/destructive intent for read-only and
//! production safety policies.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedisQueryClass {
    Read,
    Mutation,
    Dangerous,
    Unknown,
}

/// The words of a command, with the quotes and escapes of `redis-cli`.
pub(crate) fn split_command(input: &str) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut words: Vec<Vec<u8>> = Vec::new();
    let mut bytes = input.trim().bytes().peekable();
    loop {
        // A second line would otherwise become arguments of the first.
        let mut is_new_line = false;
        while let Some(blank) = bytes.next_if(u8::is_ascii_whitespace) {
            is_new_line |= blank == b'\n';
        }
        if bytes.peek().is_none() {
            break;
        }
        if is_new_line {
            return Err("Only one command can run at a time");
        }
        let mut word = Vec::new();
        while let Some(byte) = bytes.next_if(|byte| !byte.is_ascii_whitespace()) {
            match byte {
                b'\'' => loop {
                    match bytes.next().ok_or(UNTERMINATED)? {
                        b'\'' => break,
                        b'\\' if bytes.next_if_eq(&b'\'').is_some() => word.push(b'\''),
                        byte => word.push(byte),
                    }
                },
                b'"' => loop {
                    match bytes.next().ok_or(UNTERMINATED)? {
                        b'"' => break,
                        b'\\' => word.push(match bytes.next().ok_or(UNTERMINATED)? {
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'b' => 8,
                            b'a' => 7,
                            b'x' => {
                                let mut digit = || {
                                    let digit = char::from(bytes.next()?).to_digit(16)?;
                                    u8::try_from(digit).ok()
                                };
                                match (digit(), digit()) {
                                    (Some(high), Some(low)) => high * 16 + low,
                                    _ => return Err("Expected two hexadecimal digits after \\x"),
                                }
                            }
                            byte => byte,
                        }),
                        byte => word.push(byte),
                    }
                },
                byte => word.push(byte),
            }
        }
        words.push(word);
    }
    match words.is_empty() {
        true => Err("Empty command"),
        false => Ok(words),
    }
}

const UNTERMINATED: &str = "Unterminated quoted string";

pub fn classify(query: &str) -> RedisQueryClass {
    let Ok(parts) = split_command(query) else {
        return RedisQueryClass::Unknown;
    };
    let mut words = parts
        .iter()
        .map(|part| String::from_utf8_lossy(part).to_ascii_uppercase());
    let Some(cmd) = words.next() else {
        return RedisQueryClass::Unknown;
    };
    let sub = words.next();

    if is_dangerous_command(&cmd, sub.as_deref()) {
        return RedisQueryClass::Dangerous;
    }

    if is_read_command(&cmd, sub.as_deref()) {
        return RedisQueryClass::Read;
    }

    if is_mutation_command(&cmd, sub.as_deref()) {
        return RedisQueryClass::Mutation;
    }

    RedisQueryClass::Unknown
}

fn is_dangerous_command(cmd: &str, sub: Option<&str>) -> bool {
    match cmd {
        "FLUSHALL" | "FLUSHDB" | "SHUTDOWN" | "SWAPDB" => true,
        // Server-side Lua / Redis Functions can invoke any other command
        // (including CONFIG / MODULE / SHUTDOWN). MIGRATE can exfiltrate data
        // to an arbitrary host. Treat as dangerous, not mere mutations.
        "EVAL" | "EVALSHA" | "FCALL" | "MIGRATE" => true,
        "CONFIG" => matches!(sub, Some("SET" | "REWRITE" | "RESETSTAT")),
        "SCRIPT" => matches!(sub, Some("FLUSH" | "KILL")),
        "FUNCTION" => matches!(sub, Some("FLUSH" | "DELETE" | "RESTORE")),
        "MODULE" => matches!(sub, Some("LOAD" | "LOADEX" | "UNLOAD")),
        "ACL" => matches!(sub, Some("SETUSER" | "DELUSER" | "LOAD" | "SAVE")),
        "CLUSTER" => matches!(sub, Some("RESET" | "FAILOVER")),
        _ => false,
    }
}

fn is_read_command(cmd: &str, sub: Option<&str>) -> bool {
    match cmd {
        "PING" | "ECHO" | "TIME" | "INFO" | "DBSIZE" | "TYPE" | "TTL" | "PTTL" | "EXISTS"
        | "SCAN" | "HSCAN" | "SSCAN" | "ZSCAN" | "KEYS" | "SELECT" | "AUTH" | "HELLO" => true,
        "GET" | "MGET" | "GETRANGE" | "STRLEN" => true,
        "HGET" | "HMGET" | "HGETALL" | "HKEYS" | "HVALS" | "HLEN" | "HEXISTS" => true,
        "LINDEX" | "LLEN" | "LRANGE" | "LPOS" => true,
        "SISMEMBER" | "SMISMEMBER" | "SMEMBERS" | "SCARD" | "SRANDMEMBER" => true,
        "ZCARD" | "ZRANGE" | "ZREVRANGE" | "ZRANK" | "ZREVRANK" | "ZSCORE" | "ZCOUNT" => true,
        "XRANGE" | "XREVRANGE" | "XLEN" | "XREAD" => true,
        "XINFO" => true,
        "CLIENT" => matches!(
            sub,
            Some("ID" | "INFO" | "LIST" | "GETNAME" | "TRACKINGINFO" | "NO-EVICT" | "NO-TOUCH")
        ),
        "COMMAND" => true,
        "FCALL_RO" => true,
        _ => false,
    }
}

fn is_mutation_command(cmd: &str, sub: Option<&str>) -> bool {
    match cmd {
        "SET" | "SETEX" | "PSETEX" | "MSET" | "MSETNX" | "APPEND" | "GETSET" | "SETRANGE"
        | "INCR" | "INCRBY" | "INCRBYFLOAT" | "DECR" | "DECRBY" => true,
        "DEL" | "UNLINK" | "EXPIRE" | "PEXPIRE" | "EXPIREAT" | "PEXPIREAT" | "PERSIST"
        | "RENAME" | "RENAMENX" | "MOVE" | "COPY" => true,
        "HSET" | "HMSET" | "HSETNX" | "HDEL" | "HINCRBY" | "HINCRBYFLOAT" => true,
        "LPUSH" | "RPUSH" | "LPOP" | "RPOP" | "LSET" | "LTRIM" | "LINSERT" | "LMOVE" | "BLMOVE"
        | "BLPOP" | "BRPOP" | "RPOPLPUSH" | "BRPOPLPUSH" => true,
        "SADD" | "SREM" | "SPOP" | "SMOVE" => true,
        "ZADD" | "ZREM" | "ZINCRBY" | "ZPOPMIN" | "ZPOPMAX" | "ZREMRANGEBYRANK"
        | "ZREMRANGEBYSCORE" | "ZREMRANGEBYLEX" => true,
        "XADD" | "XDEL" | "XTRIM" | "XSETID" | "XCLAIM" | "XAUTOCLAIM" => true,
        "XGROUP" => matches!(
            sub,
            Some("CREATE" | "CREATECONSUMER" | "DELCONSUMER" | "DESTROY" | "SETID")
        ),
        "MULTI" | "EXEC" | "DISCARD" | "WATCH" | "UNWATCH" => true,
        "PUBLISH" | "SPUBLISH" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(input: &str) -> Vec<String> {
        split_command(input)
            .unwrap()
            .into_iter()
            .map(|word| String::from_utf8(word).unwrap())
            .collect()
    }

    #[test]
    fn a_command_keeps_every_argument() {
        assert_eq!(words(r#"SET k "" NX"#), ["SET", "k", "", "NX"]);
        assert_eq!(words("  GET\tmykey  "), ["GET", "mykey"]);
        assert_eq!(words("SET 'my key' 'it\\'s'"), ["SET", "my key", "it's"]);
        assert_eq!(
            words(r#"SET k "a\nb\\ \"é\"""#),
            ["SET", "k", "a\nb\\ \"é\""]
        );
        assert_eq!(words("EVAL 'return\n1' 0"), ["EVAL", "return\n1", "0"]);
        assert_eq!(split_command(r#"GET "\xff\x00""#).unwrap()[1], [255, 0]);
    }

    #[test]
    fn what_is_not_one_command_is_refused() {
        for input in [
            "",
            "  ",
            "SET k \"open",
            "RPUSH l x\nRPUSH l y",
            r#"GET "\xg0""#,
        ] {
            assert!(split_command(input).is_err(), "{input}");
        }
        assert_eq!(classify("\"FLUSHALL\""), RedisQueryClass::Dangerous);
        assert_eq!(classify("GET k\nFLUSHALL"), RedisQueryClass::Unknown);
    }

    #[test]
    fn classifies_read_commands() {
        assert_eq!(classify("GET mykey"), RedisQueryClass::Read);
        assert_eq!(
            classify("XRANGE mystream - + COUNT 10"),
            RedisQueryClass::Read
        );
        assert_eq!(classify("SELECT 2"), RedisQueryClass::Read);
    }

    #[test]
    fn classifies_mutation_commands() {
        assert_eq!(classify("SET mykey value"), RedisQueryClass::Mutation);
        assert_eq!(
            classify("HSET myhash field value"),
            RedisQueryClass::Mutation
        );
        assert_eq!(classify("XADD mystream * f v"), RedisQueryClass::Mutation);
    }

    #[test]
    fn classifies_dangerous_commands() {
        assert_eq!(classify("FLUSHALL"), RedisQueryClass::Dangerous);
        assert_eq!(
            classify("CONFIG SET appendonly no"),
            RedisQueryClass::Dangerous
        );
        assert_eq!(classify("SCRIPT FLUSH"), RedisQueryClass::Dangerous);
        assert_eq!(classify("EVAL \"return 1\" 0"), RedisQueryClass::Dangerous);
        assert_eq!(classify("EVALSHA abc123 0"), RedisQueryClass::Dangerous);
        assert_eq!(classify("FCALL myfunc 0"), RedisQueryClass::Dangerous);
        assert_eq!(
            classify("MIGRATE host 6379 key 0 5000"),
            RedisQueryClass::Dangerous
        );
        assert_eq!(
            classify("MODULE LOAD /tmp/x.so"),
            RedisQueryClass::Dangerous
        );
    }

    #[test]
    fn unknown_when_empty_or_unrecognized() {
        assert_eq!(classify(""), RedisQueryClass::Unknown);
        assert_eq!(classify("   "), RedisQueryClass::Unknown);
        assert_eq!(classify("MYMODULE.CUSTOM foo"), RedisQueryClass::Unknown);
    }
}
