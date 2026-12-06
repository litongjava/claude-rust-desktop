//! Setup guides for the built-in IM channels, shown by `/im CHANNEL`.

use deepseek_code_core::config::ui_language::text as t;
use deepseek_code_im::channels::slack::SLACK_APP_MANIFEST;

/// One line per channel for the `/im` overview.
pub fn overview() -> String {
    let rows = [
        ("wechat", t("WeChat, scan a QR code", "微信，扫码登录")),
        (
            "feishu",
            t(
                "Feishu custom app (open.feishu.cn)",
                "飞书企业自建应用（open.feishu.cn）",
            ),
        ),
        (
            "lark",
            t(
                "Lark custom app (open.larksuite.com)",
                "Lark 自建应用（open.larksuite.com）",
            ),
        ),
        (
            "dingtalk",
            t("DingTalk robot or group webhook", "钉钉机器人或群 Webhook"),
        ),
        (
            "telegram",
            t(
                "Telegram bot from @BotFather",
                "Telegram 机器人（@BotFather）",
            ),
        ),
        (
            "slack",
            t("Slack app in Socket Mode", "Slack 应用（Socket Mode）"),
        ),
        (
            "qq",
            t(
                "QQ bot, scan a QR code with mobile QQ",
                "QQ 机器人，手机 QQ 扫码",
            ),
        ),
    ];
    let mut text = String::from(t("Setup guides:", "接入指引："));
    for (id, summary) in rows {
        text.push_str(&format!("\n  /im {id:<9} {summary}"));
    }
    text.push_str(t(
        "\nAfter logging in, run `dcl im run` in a terminal to start answering messages.",
        "\n登录后在终端运行 `dcl im run` 开始收发消息。",
    ));
    text
}

/// The setup steps for one channel, or `None` for an unknown name.
pub fn guide(channel: &str, extra: &str) -> Option<String> {
    let steps: &str = match channel {
        "wechat" => t(
            "WeChat (iLink)
  1. dcl im login wechat [--name ALIAS]
     Scan the QR code with WeChat on your phone and confirm.
  2. dcl im run
  3. Send /help to the bot in WeChat.",
            "微信（iLink）
  1. dcl im login wechat [--name 备注名]
     用手机微信扫描终端里的二维码并确认。
  2. dcl im run
  3. 在微信里给机器人发送 /help。",
        ),
        "feishu" | "lark" => {
            return Some(if channel == "feishu" {
                feishu_guide("Feishu", "飞书", "https://open.feishu.cn/app", "feishu")
            } else {
                feishu_guide("Lark", "Lark", "https://open.larksuite.com/app", "lark")
            })
        }
        "dingtalk" => t(
            "DingTalk
  Robot (private chat and direct sends):
  1. On https://open-dev.dingtalk.com create an internal app and add the Robot feature.
  2. Copy its AppKey, AppSecret and RobotCode.
  3. dcl im login dingtalk --app-id APPKEY --app-secret APPSECRET --robot-code ROBOTCODE
  Group webhook (notifications only):
     dcl im login dingtalk --webhook-url \"https://oapi.dingtalk.com/robot/send?access_token=...\"",
            "钉钉
  企业内部机器人（私聊与单发）：
  1. 在 https://open-dev.dingtalk.com 创建企业内部应用并添加机器人能力。
  2. 复制 AppKey、AppSecret 和 RobotCode。
  3. dcl im login dingtalk --app-id APPKEY --app-secret APPSECRET --robot-code ROBOTCODE
  自定义群机器人 Webhook（仅推送通知）：
     dcl im login dingtalk --webhook-url \"https://oapi.dingtalk.com/robot/send?access_token=...\"",
        ),
        "telegram" => t(
            "Telegram
  1. In Telegram, message @BotFather, send /newbot and follow the prompts.
  2. Copy the bot token (123456789:AA...) and the bot username.
  3. dcl im login telegram --token TOKEN --robot-code BOT_USERNAME
  4. dcl im run, then message the bot. In groups it answers commands and @mentions.",
            "Telegram
  1. 在 Telegram 里给 @BotFather 发送 /newbot，按提示创建机器人。
  2. 复制 Bot Token（123456789:AA...）和机器人用户名。
  3. dcl im login telegram --token TOKEN --robot-code 机器人用户名
  4. dcl im run，然后给机器人发消息。群聊中只响应指令和 @ 提及。",
        ),
        "slack" if extra == "manifest" => return Some(SLACK_APP_MANIFEST.trim_end().to_string()),
        "slack" => t(
            "Slack (Socket Mode, no public URL needed)
  1. Open https://api.slack.com/apps?new_app=1, Create an App, Paste a manifest.
     Pick the workspace, then paste the manifest that /im slack manifest prints (YAML tab),
     Next, Create.
  2. Under Install App, install to your workspace and Allow. Copy the
     Bot User OAuth Token (xoxb-...).
  3. Under Basic Information > App-Level Tokens, Generate Token and Scopes,
     add the scope connections:write and copy the token (xapp-...).
  4. dcl im login slack --token xoxb-... --app-token xapp-...
  5. dcl im run, then open the app under Apps in Slack and send it a message.
     Slack keeps messages that start with / for its own commands, so send
     commands as @DeepSeek Code /help. In a channel, /invite the app and
     @mention it; each mention gets a thread.",
            "Slack（Socket Mode，无需公网地址）
  1. 打开 https://api.slack.com/apps?new_app=1，点 Create an App，选 Paste a manifest。
     选择工作区，在 YAML 页粘贴 /im slack manifest 输出的清单，点 Next 再点 Create。
  2. 在 Install App 安装到工作区并点 Allow，复制
     Bot User OAuth Token（xoxb-...）。
  3. 在 Basic Information > App-Level Tokens 点 Generate Token and Scopes，
     添加 connections:write 权限，复制生成的令牌（xapp-...）。
  4. dcl im login slack --token xoxb-... --app-token xapp-...
  5. dcl im run，然后在 Slack 的 Apps 下打开应用给它发消息。
     Slack 会拦截以 / 开头的消息，指令请这样发：@DeepSeek Code /help。
     在频道中先 /invite 应用再 @ 它，每次提及会开一个话题（thread）。",
        ),
        "qq" => t(
            "QQ (QQ Open Platform bot)
  1. dcl im login qq [--name ALIAS]
     Scan the QR code with mobile QQ and confirm; this creates a bot bound to you.
     An existing bot from https://q.qq.com works too:
     dcl im login qq --app-id APPID --app-secret APPSECRET
  2. dcl im run, then message the bot in QQ. In a group, add the bot and @ it.
  Replies render as Markdown. QQ accepts 4 replies per private message (within
  60 minutes) and 5 per group @-message (within 5 minutes); the rest of a long
  answer arrives after your next message.",
            "QQ（QQ 开放平台机器人）
  1. dcl im login qq [--name 备注名]
     用手机 QQ 扫码并确认，会创建一个绑定到你的机器人。
     也可使用 https://q.qq.com 上已有的机器人：
     dcl im login qq --app-id APPID --app-secret APPSECRET
  2. dcl im run，然后在 QQ 里给机器人发消息。群聊中先把机器人拉进群，再 @ 它。
  回复以 Markdown 显示。QQ 对每条私聊消息最多接受 4 条回复（60 分钟内），
  群聊 @ 消息 5 条（5 分钟内）；长回答的剩余部分在你下次发消息后补发。",
        ),
        _ => return None,
    };
    Some(steps.to_string())
}

fn feishu_guide(name_en: &str, name_zh: &str, console: &str, id: &str) -> String {
    if deepseek_code_core::config::ui_language::is_chinese() {
        format!(
            "{name_zh}
  1. 在 {console} 创建企业自建应用，添加机器人（Bot）能力。
  2. 权限管理中添加 im:message.p2p_msg:readonly 和 im:message:send_as_bot；
     群内 @ 还需要 im:message.group_at_msg:readonly。
  3. dcl im login {id} --app-id APP_ID --app-secret APP_SECRET
  4. 事件与回调中选择长连接接收事件，添加 im.message.receive_v1。
  5. 创建版本并发布，然后运行 dcl im run，在{name_zh}里给机器人发 /help。"
        )
    } else {
        format!(
            "{name_en}
  1. On {console} create a custom app and add the Bot feature.
  2. Under Permissions & Scopes add im:message.p2p_msg:readonly and im:message:send_as_bot;
     group @mentions also need im:message.group_at_msg:readonly.
  3. dcl im login {id} --app-id APP_ID --app-secret APP_SECRET
  4. Under Events & Callbacks choose the persistent connection and add im.message.receive_v1.
  5. Create and publish a version, run dcl im run, then send /help to the bot in {name_en}."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_im::channels::BUILTIN_CHANNELS;

    #[test]
    fn every_builtin_channel_has_a_guide_and_an_overview_row() {
        let overview = overview();
        for id in BUILTIN_CHANNELS {
            let guide = guide(id, "").unwrap_or_else(|| panic!("{id} has no guide"));
            assert!(
                guide.contains(&format!("dcl im login {id}")),
                "{id}: {guide}"
            );
            assert!(overview.contains(&format!("/im {id}")), "{id}");
        }
        assert!(guide("matrix", "").is_none());
    }

    #[test]
    fn slack_manifest_is_printable() {
        let manifest = guide("slack", "manifest").unwrap();
        assert!(manifest.contains("socket_mode_enabled: true"));
        assert!(guide("slack", "").unwrap().contains("/im slack manifest"));
    }
}
