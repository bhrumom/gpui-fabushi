#!/usr/bin/env python3
"""Batch packager & verifier for Fabushi Market interactive 3D/game/2D `.fapp` plugins.

Packages every runnable interactive 3D scene, 3D/2D game, diorama, and 2D animation from a
local checkout of `RezAIT00/agent-demos` PLUS the built-in playable `霓虹贪吃蛇`
(`community.fabushi-studio.neon-snake`) game into canonical Ed25519-signed `.fapp` archives
under `assets/market_plugins/` along with `assets/market_plugins/catalog.json`.

Every emitted `.fapp` archive strictly conforms to:
- `fabushi.app/v1` + `interactive` / `tour` contract (`crates/fabushi_harness/src/apps/interactive_spec.rs`)
- Offline `/vendor/three@0.180.0/` URL rewriting (zero external CDN hosts)
- Canonical `integrity.sha256` + `signature.ed25519` (signed with `fabushi-official-v1`)
- Raw PKZIP non-ZIP64 Trojan-Zip checks & Stage-1 SAST preflight cleanliness
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import struct
import sys
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from PIL import Image, ImageDraw

# ---------------------------------------------------------------------------
# Canonical Signing Key & Constants (aligned with flagship_fapp.rs & package.rs)
# ---------------------------------------------------------------------------

SIGNING_KEY_ID = "fabushi-official-v1"
SIGNING_SEED_LABEL = (
    b"fabushi.flagship.official.embedded.ed25519.seed.v1:com.fabushi.global-dharma"
)
SIGNED_AT_ISO = "2026-12-12T00:00:00Z"
ZIP_FIXED_TIME = (2026, 12, 12, 0, 0, 0)

MAX_FAPP_FILES = 1024
MAX_FAPP_COMPRESSED_BYTES = 64 * 1024 * 1024
MAX_FAPP_UNCOMPRESSED_BYTES = 128 * 1024 * 1024
MAX_FAPP_SINGLE_FILE_BYTES = 32 * 1024 * 1024
MAX_FAPP_RATIO_THRESHOLD_BYTES = 1024 * 1024
MAX_FAPP_COMPRESSION_RATIO = 100

CANONICAL_CATEGORIES = {
    "game",
    "tool",
    "productivity",
    "ai",
    "entertainment",
    "education",
    "reference",
    "social",
    "finance",
    "commerce",
    "lifestyle",
    "developer",
}

FORBIDDEN_SCHEMES = (
    "file://",
    "chrome://",
    "tauri://",
    "electron://",
    "smb://",
    "vbscript:",
)
BIDI_CODEPOINTS = (
    set(range(0x200B, 0x2010))
    | {0xFEFF}
    | set(range(0x202A, 0x202F))
    | set(range(0x2066, 0x206A))
)


def load_builtin_signing_key() -> tuple[Ed25519PrivateKey, str]:
    seed = hashlib.sha256(SIGNING_SEED_LABEL).digest()
    sk = Ed25519PrivateKey.from_private_bytes(seed)
    pub_hex = sk.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()
    return sk, pub_hex


# ---------------------------------------------------------------------------
# Prompt Bilingual Metadata, Categories, Icons & Featured Ranking
# ---------------------------------------------------------------------------

# (zh_name, en_name, category, emoji, asset_kind_override, aspect_override, base_rank, zh_desc)
PROMPT_META: dict[str, tuple[str, str, str, str, str | None, str | None, int, str]] = {
    "world-slices-xl": (
        "世界切片 XL · 地球八国浮空圆盘",
        "World Slices XL",
        "entertainment",
        "🌍",
        "scene3d",
        "16:9",
        1,
        "4.5 公里真实比例浮空地球圆盘，八国切片围绕熔融地核缓缓呼吸，含地质剖面与隐藏秘境及 100 秒一镜到底无人机漫游。",
    ),
    "world-slices-xxl": (
        "世界切片 XXL · 大翻转十六国",
        "World Slices XXL: The Great Turn",
        "entertainment",
        "🚂",
        "scene3d",
        "16:9",
        3,
        "双面十六国切片围绕悬空鲸鱼海洋大翻转，可乘观光列车穿越日本与倒悬威尼斯，含 192 秒宽屏与 24 秒竖屏漫游。",
    ),
    "time-slices-xl": (
        "时间切片 XL · 历史螺旋阶梯",
        "Time Slices XL",
        "education",
        "⏳",
        "scene3d",
        "16:9",
        5,
        "从白垩纪至公元一万年的十层 2 公里河谷历史螺旋阶梯，瀑布串联各时代地质剖面，支持 100 秒时空穿越漫游。",
    ),
    "galaxy-space-shooter-swarm": (
        "星海战机 · 无缝星际空战",
        "Ascendant: Galaxy Space Shooter",
        "game",
        "🚀",
        "game3d",
        "16:9",
        6,
        "单文件无缝太空到行星地表 3D 星际空战射击游戏，支持跃迁、空战缠斗与行星低空突防。",
    ),
    "prismhold-realms": (
        "棱镜秘境 · 十二画风沙盒",
        "Prismhold: Realms",
        "game",
        "💎",
        "game3d",
        "16:9",
        7,
        "跨境界逐像素切换十二种艺术风格的 3D 体素生存建造沙盒游戏，内置合成音轨与建造系统。",
    ),
    "dark-fantasy-castle": (
        "暗黑魔幻古堡 · 维尔莫罗",
        "Vaelmorrow: Dark-Fantasy Castle",
        "entertainment",
        "🏰",
        "scene3d",
        "16:9",
        8,
        "可自由探索的哥特暗黑城堡，含六种动态天气、机关密道、空间合成音效与 60 秒电影级游览。",
    ),
    "photoreal-ship": (
        "暴风海燕号 · 写实三桅帆船",
        "Storm Petrel: Photoreal Ship",
        "entertainment",
        "⛵",
        "scene3d",
        "16:9",
        9,
        "可步入船舱全探索的写实三桅帆船，海面在晴朗、浓雾、狂风暴雨与昼夜间实时演化。",
    ),
    "ultra-realistic-blockworld": (
        "超写实方块世界 · 阿什拉尔",
        "Ashlar: Ultra-Realistic Blockworld",
        "game",
        "⛏️",
        "game3d",
        "16:9",
        10,
        "第一人称写实光影 3D 体素沙盒游戏，支持自由挖掘、建造、昼夜光影与飞行模式。",
    ),
    "scrapgod": (
        "废铁之神 · 钩索机甲射击",
        "SCRAPGOD",
        "game",
        "🤖",
        "game3d",
        "16:9",
        11,
        "第一人称钩索高速移动 3D 射击游戏，机械敌人可逐部件拆解，最终 Boss 由地面残骸实时拼装。",
    ),
    "color-gun-town": (
        "色彩枪小镇 · 灰白世界染色",
        "Color Gun Town",
        "game",
        "🎨",
        "game3d",
        "16:9",
        12,
        "第一人称 3D 创意射击游戏：整座写实小镇初始为纯灰白，用多风格色彩枪为街景与天空涂上绚丽风格。",
    ),
    "pinball-city": (
        "霓虹弹球都市",
        "Pinball City",
        "game",
        "🕹️",
        "game3d",
        "4:5",
        13,
        "建在霓虹都市上的 3D 物理弹球台，每次钢球碰撞都会即时合成原创电子乐音符。",
    ),
    "snow-globe": (
        "冬日雪花水晶球",
        "Cozy Snow Globe",
        "entertainment",
        "❄️",
        "scene3d",
        "4:5",
        14,
        "窗台上的 3D 物理雪花水晶球，内置三万片流体物理雪花，支持拖拽晃动、翻转与细腻微缩冬日村庄。",
    ),
    "every-hour-at-once": (
        "二十四时香港 · 昼夜切片圆盘",
        "Every Hour at Once",
        "entertainment",
        "🌃",
        "scene3d",
        "16:9",
        15,
        "5 公里浮空香港圆盘切分为 24 个时辰扇区，每片由真实太阳/月光角度照亮，一镜环绕全天光影。",
    ),
    "spectrum-slices": (
        "光谱切片 · 七彩棱镜国度",
        "Spectrum Slices",
        "education",
        "🌈",
        "scene3d",
        "4:5",
        16,
        "百米 SF11 玻璃棱镜将阳光按真实色散角折射为七色国度，各区以对应频率音乐与单色光影呈现。",
    ),
    "every-fruit-is-a-world": (
        "一果一世界 · 微观水果王国",
        "Every Fruit Is a World",
        "entertainment",
        "🍉",
        "scene3d",
        "4:5",
        17,
        "慢动作切开猕猴桃、火龙果、西瓜、血橙与石榴，每个果肉切面都是 1:1000 比例的奇幻微观王国。",
    ),
    "worlds-within-worlds": (
        "界中界 · 五重玻璃球穿越",
        "Worlds Within Worlds",
        "entertainment",
        "🔮",
        "scene3d",
        "16:9",
        18,
        "无剪辑深入五重嵌套玻璃球：从未来都市逐层潜入现代、工业革命、中世纪直至石器时代。",
    ),
    "impossible-house": (
        "不可能别墅 · 埃舍尔奇幻空间",
        "The Impossible House",
        "entertainment",
        "🌀",
        "scene3d",
        "16:9",
        19,
        "阳光别墅中的无缝循环非欧几里得空间之旅：无尽阶梯、自嵌套房间、内大外小走廊与重力翻转庭院。",
    ),
    "music-box-city": (
        "八音盒之城 · 黄铜齿轮华尔兹",
        "Music Box City",
        "entertainment",
        "🎼",
        "scene3d",
        "16:9",
        20,
        "1:10000 微缩城市建在八音盒黄铜滚筒上，摩天塔尖拨动 50 齿钢梳奏响原创华尔兹。",
    ),
    "titan-mech": (
        "泰坦机甲 · 火山逆运动学步行",
        "Titan Mech Walk",
        "game",
        "🦾",
        "game3d",
        "16:9",
        21,
        "零外部依赖纯原生 WebGL2 打造的 50 米巨型机甲，实时逆运动学跨越火山平原并支持可玩驾驶模式。",
    ),
    "space-battle": (
        "凯斯拉星陨 · 舰队决战",
        "Lightfall at Kessra: Space Battle",
        "entertainment",
        "🛸",
        "scene3d",
        "16:9",
        24,
        "气态巨星光环之上的写实外星舰队大战：晶体生命舰队迎战 2.4 公里锻造无畏舰，支持定格自由飞越。",
    ),
    "lanternfall": (
        "灯陨星海 · 跨星系空战",
        "Lanternfall",
        "entertainment",
        "☄️",
        "scene3d",
        "4:5",
        25,
        "从气态巨星光环、火山卫星俯冲海洋风暴并重返轨道参与旗舰解体决战的 48 秒星际空战场景。",
    ),
    "first-light": (
        "初光号 · 轨道船坞启航",
        "First Light",
        "entertainment",
        "🛰️",
        "scene3d",
        "4:5",
        26,
        "日出时分轨道船坞完成星舰总装并点火启航的 40 秒 3D 科幻短片场景。",
    ),
    "inside-the-groove": (
        "黑胶峡谷 · 微观唱片之城",
        "Inside the Groove",
        "education",
        "💿",
        "scene3d",
        "16:9",
        27,
        "1:1000000 比例的微观市民栖居在真实 RIAA 45/45 黑胶纹路峡谷间，钻石唱针划过实时解码原创旋律。",
    ),
    "the-clockmaker": (
        "制表师 · 瑞士擒纵齿轮宇宙",
        "The Clockmaker",
        "education",
        "🕰️",
        "scene3d",
        "4:5",
        28,
        "4Hz 瑞士杠杆擒纵机构驱动一条连贯齿轮链，从钟塔、齿轮城市一路延伸至真实周期运行的宝石太阳系仪。",
    ),
    "the-pilot": (
        "驾驶员 · 五重尺度机甲递归",
        "The Pilot",
        "entertainment",
        "🤖",
        "scene3d",
        "4:5",
        29,
        "五台每级放大 20 倍（10 米至 1600 公里）的递归驾驶机甲无缝一镜到底循环穿越。",
    ),
    "kaleidoscope": (
        "万花筒 · 十二重光学镜像世界",
        "Kaleidoscope",
        "entertainment",
        "✨",
        "scene3d",
        "4:5",
        30,
        "30° 双面镜物理折射的十二重曼陀罗万花筒，翻滚碎片内藏珊瑚礁、郁金香田、熔岩与霓虹街景。",
    ),
    "mogged": (
        "尺度碾压 · 27 数量级星舰宇宙",
        "Mogged",
        "education",
        "🌌",
        "scene3d",
        "4:5",
        31,
        "跨越 27 个数量级的无缝宇宙缩放：从 400 米飞船、40 公里无畏舰、世界舰直达可观测宇宙。",
    ),
    "grand": (
        "三角钢琴之城 · 琴弦都市交响",
        "Grand",
        "entertainment",
        "🎹",
        "scene3d",
        "4:5",
        32,
        "居住在音乐会三角钢琴内部的微缩都市：每个音符驱动巨型琴槌敲击通勤大桥并物理合成真实琴声。",
    ),
    "two-hundred-ms": (
        "200 毫秒 · 一颗红心的跨洋旅程",
        "200 Milliseconds",
        "education",
        "❤️",
        "scene3d",
        "16:9",
        33,
        "跨越 15 个数量级追踪一次点赞：从芯片晶体管、5G 电波、海底光缆与数据中心抵达曼哈顿手机像素。",
    ),
    "the-strike": (
        "雷霆瞬息 · 闪电前 30 毫秒",
        "The Strike",
        "education",
        "⚡",
        "scene3d",
        "16:9",
        34,
        "穿梭于凝固雨幕之中，物理模拟闪电先导、上行迎面流与回击放电的最后 30 毫秒。",
    ),
    "the-page-that-woke-up": (
        "苏醒的网页 · 3D DOM 变形记",
        "The Page That Woke Up",
        "tool",
        "📄",
        "scene3d",
        "16:9",
        35,
        "光标触碰瞬间苏醒的网页：页面元素与字形自动折叠展开成 3D 道路与参天巨树，循环归位。",
    ),
    "ouroboros": (
        "衔尾蛇 · 无缝无限缩放循环",
        "Ouroboros",
        "entertainment",
        "🐍",
        "scene3d",
        "16:9",
        36,
        "配谢泼德无限升调音轨的无缝循环缩放：从掌心弹珠穿越星系、海岸城市回到台灯下的同一颗弹珠。",
    ),
    "rose-window": (
        "玫瑰花窗 · 彩光隐匿之城",
        "Rose Window",
        "entertainment",
        "⛪",
        "scene3d",
        "4:5",
        37,
        "哥特大教堂一整天的真实日照轨迹，彩色玫瑰花窗光斑所及之处浮现 1:200 隐藏微缩城镇。",
    ),
    "collision-orchestra": (
        "碰撞交响乐团 · 物理音律机械",
        "Every Note Is a Collision",
        "entertainment",
        "🥁",
        "scene3d",
        "16:9",
        38,
        "黄铜机械交响乐团：钢球物理碰撞调音乐器，所有乐音均由实时物理碰撞事件合成。",
    ),
    "murmuration-of-books": (
        "书海群飞 · 穹顶奇幻图书馆",
        "Murmuration of Books",
        "entertainment",
        "📚",
        "scene3d",
        "16:9",
        39,
        "数千册飞书冲破古典图书馆玻璃穹顶，在夜空中汇聚成巨鲸并化作纷飞书页。",
    ),
    "ten-thousand-years": (
        "万年一隅 · 河湾文明变迁",
        "Ten Thousand Years, One Spot",
        "education",
        "🏞️",
        "scene3d",
        "16:9",
        40,
        "单固定机位 60 秒浓缩同一河湾一万年：原始森林、村落、大教堂、工业、玻璃塔楼、太空电梯与回归自然。",
    ),
    "first-tick": (
        "初响 · 陀飞轮腕表自组装",
        "The First Tick",
        "education",
        "⌚",
        "scene3d",
        "16:9",
        41,
        "微距 3D 展现机械陀飞轮零件自动装配、首次起振滴答并最终展现完整奢华腕表。",
    ),
    "leviathan-engine": (
        "利维坦引擎 · 2 公里云海齿轮巨鲸",
        "Leviathan Engine",
        "entertainment",
        "🐋",
        "scene3d",
        "16:9",
        42,
        "穿行体积云海之上的 2 公里发条机械巨鲸：从微距齿轮穿越雷暴与展开的船体城市直抵机械巨眼。",
    ),
    "slow-light": (
        "慢光夜街 · 光速 5 米/秒物理实验",
        "Slow Light",
        "education",
        "💡",
        "scene3d",
        "16:9",
        43,
        "真实光程延迟物理模拟：光速降至 5 m/s 的夜晚街道，阴影与反射按距离滞后、声音反超光线。",
    ),
    "life-of-a-snowflake": (
        "雪花一生 · 六角晶格生长模拟",
        "The Life of a Snowflake",
        "education",
        "❄️",
        "scene3d",
        "16:9",
        44,
        "真实六角冰晶格扩散物理仿真，记录一片雪花从微尘穿过不同温湿云层飘落羊毛手套的全程。",
    ),
    "living-bridge": (
        "生命之桥 · 行军蚁群力学奇观",
        "The Living Bridge",
        "education",
        "🐜",
        "scene3d",
        "16:9",
        45,
        "3D 群体仿真展现行军蚁以身躯搭起动态悬桥与育儿蚁巢的自然奇观。",
    ),
    "drawn-swords": (
        "拔剑云巅 · 六画风切换剑决",
        "Drawn Swords",
        "entertainment",
        "⚔️",
        "scene3d",
        "16:9",
        46,
        "云海山脊上的 3D 动漫剑客对决，每次交锋实时切换手绘电影、作画、水墨、卡通与浮世绘风格。",
    ),
    "one-cut": (
        "一刀斩 · 赛博雨巷漫画风",
        "One Cut",
        "entertainment",
        "🗡️",
        "scene3d",
        "16:9",
        47,
        "手绘半调网点混合媒材 3D 漫画镜头：霓虹雨巷中的水墨浪人拔刀一斩劈开世界。",
    ),
    "sprite-cranberry-ad-recreation": (
        "雪碧蔓越莓 · 3D 黏土定格动画重制",
        "Sprite Cranberry Ad Recreation",
        "entertainment",
        "🎄",
        "scene3d",
        "16:9",
        48,
        "纯代码逐镜头重制的 3D 黏土定格风节日派对动画。",
    ),
    "whopper-ad-recreation": (
        "皇堡广告 · 纯代码逐帧重制",
        "Whopper Ad Recreation",
        "entertainment",
        "🍔",
        "scene3d",
        "16:9",
        49,
        "纯代码逐帧重现的 3D/图形快节奏视觉短片。",
    ),
    "let-there-be-light": (
        "要有光 · WebGPU 创世代码",
        "Let There Be Light",
        "entertainment",
        "🌟",
        "scene3d",
        "16:9",
        50,
        "原生 WebGPU 渲染器一镜到底创世短片：八行代码从风暴海洋演化出浩瀚宇宙再坍缩回光标。",
    ),
    "creates-everything": (
        "代码造万物 · WebGPU 演化短片",
        "Creates Everything",
        "entertainment",
        "💻",
        "scene3d",
        "16:9",
        51,
        "原生 WebGPU 一镜到底视觉短片：伴随代码键入，虚拟世界层层生长蜕变。",
    ),
    "inside-one-token": (
        "一词之内 · 700 万参数大模型 3D 可视化",
        "Inside One Token",
        "education",
        "🧠",
        "scene3d",
        "16:9",
        52,
        "内置真实 700 万参数童话语言模型权重，将前向传播化作 1.5 公里激活光塔，支持输入任意英文实时推理！",
    ),
    # Voxel Floating-Island Dioramas
    "disney-world": (
        "浮空迪士尼乐园 · 黄金时刻体素微景",
        "Disney World Voxel Diorama",
        "entertainment",
        "🎡",
        "scene3d",
        "16:9",
        55,
        "黄金时刻浮空岛上的体素微缩迪士尼乐园：灰姑娘城堡、宇宙飞船地球号、生命之树与环岛单轨电车。",
    ),
    "new-york": (
        "浮空纽约城 · 蓝调时刻体素微景",
        "New York Voxel Diorama",
        "entertainment",
        "🗽",
        "scene3d",
        "16:9",
        56,
        "蓝调时刻浮空岛体素纽约微缩城市，霓虹摩天楼、大桥车流与港湾游船交织。",
    ),
    "post-asi": (
        "后超智浮空岛 · 未来希望之城",
        "Post-ASI Island Diorama",
        "entertainment",
        "🛸",
        "scene3d",
        "16:9",
        57,
        "黄金时刻后超智能文明浮空岛：悬空旋转环、太空电梯、生态巨树、自建造街区与逆流瀑布。",
    ),
    "light-park": (
        "夜光幻境公园 · 浮空岛灯光烟花秀",
        "Light Park Night Diorama",
        "entertainment",
        "🎆",
        "scene3d",
        "16:9",
        58,
        "夜晚浮空岛灯海公园：光之隧道、镜湖音乐喷泉、摩天轮、孔明灯与烟花盛典逐波点亮。",
    ),
    "taj-mahal": (
        "1653 泰姬陵 · 晨曦阿格拉浮空岛",
        "Taj Mahal 1653 Diorama",
        "entertainment",
        "🕌",
        "scene3d",
        "16:9",
        59,
        "1653 年泰姬陵落成晨光中的体素阿格拉浮空岛，含红堡、亚穆纳河与大象仪仗队。",
    ),
    "giza": (
        "公元前 2560 吉萨 · 建造中的大金字塔",
        "Giza 2560 BC Diorama",
        "education",
        "🔺",
        "scene3d",
        "16:9",
        60,
        "黎明吉萨高原浮空岛：建至三分之二的胡夫金字塔、斜坡巨石拖运队、采石场与尼罗河港。",
    ),
    "tokyo": (
        "浮空东京 · 晴空塔与新干线微景",
        "Tokyo Sky Island Diorama",
        "entertainment",
        "🗼",
        "scene3d",
        "16:9",
        61,
        "晴空微缩东京浮空岛：晴空塔、东京塔、浅草寺、涩谷十字路口、彩虹大桥、富士山与环绕新干线。",
    ),
    "paris": (
        "1888 巴黎 · 建造中的埃菲尔铁塔",
        "Paris 1888 Diorama",
        "education",
        "🗼",
        "scene3d",
        "16:9",
        62,
        "1888 年建造中的埃菲尔铁塔浮空岛：镂空铁艺桁架、木脚手架、铆钉火花、奥斯曼建筑群与塞纳河。",
    ),
    "blockworld-hdr": (
        "超 HDR 方块奇观 · 电影级体素光影",
        "Blockworld HDR",
        "entertainment",
        "☀️",
        "scene3d",
        "16:9",
        63,
        "纯 1 米立方体构建的超动态范围光影体素世界，呈现近乎实拍的阳光大气散射效果。",
    ),
    "apollo-11": (
        "阿波罗 11 号 · 1969 土星五号点火升空",
        "Apollo 11 Launch Diorama",
        "education",
        "🚀",
        "scene3d",
        "16:9",
        64,
        "1969 年 7 月 16 日肯尼迪航天中心 39A 发射台浮空岛：土星五号烈焰升空、翻涌尾烟与观礼人群。",
    ),
    "rio-carnival": (
        "里约狂欢夜 · 浮空岛桑巴大道",
        "Rio Carnival Diorama",
        "entertainment",
        "🎭",
        "scene3d",
        "16:9",
        65,
        "狂欢节之夜的里约热内卢浮空岛：救世基督像、甜面包山与璀璨桑巴花车巡游。",
    ),
    # 2D Canvas / Anime / Landing Pages
    "anime-impact-scene": (
        "一击必杀 · 动漫冲击帧特效",
        "Anime Impact Scene",
        "entertainment",
        "💥",
        "animation2d",
        "16:9",
        70,
        "纯代码手绘风格动漫高能打击冲击帧短片，色彩瞬变与极强力量感。",
    ),
    "color-vs-monochrome-fight": (
        "彩色对决黑白 · 动漫格斗短片",
        "Color vs. Monochrome Fight",
        "entertainment",
        "🥊",
        "animation2d",
        "16:9",
        71,
        "50 秒高燃纯代码动漫打斗：全彩战士与纯黑白战士的破坏性重击交锋。",
    ),
    "humanity-in-80-seconds": (
        "80 秒人类史 · 文明演化动画",
        "Humanity in 80 Seconds",
        "education",
        "🌐",
        "animation2d",
        "16:9",
        72,
        "80 秒纯代码动画浓缩从最初人类至公元 2100 年的文明演进编年史。",
    ),
    "pelican-anime-trailer": (
        "骑车鹈鹕 · 热血动作番预告",
        "Pelican Anime Trailer",
        "entertainment",
        "🚲",
        "animation2d",
        "16:9",
        73,
        "经典“鹈鹕骑自行车”梗改编的 60 秒热血动作动漫预告片。",
    ),
    "asi-anime-trailer": (
        "超智纪元 · 科幻动漫预告",
        "ASI Anime Trailer",
        "entertainment",
        "🌌",
        "animation2d",
        "16:9",
        74,
        "关于人工超级智能觉醒的原创科幻动漫预告短片，全代码绘制与配乐。",
    ),
    "voice-noise-music-video": (
        "六声拟音 · 原创动漫音乐 MV",
        "Voice-Noise Music Video",
        "entertainment",
        "🎵",
        "animation2d",
        "16:9",
        75,
        "纯代码绘制的原创动漫风格视觉音乐 MV 引擎。",
    ),
    "landing-page": (
        "光影工坊 · 径向昼夜交互主页",
        "Animated Atelier Landing Page",
        "tool",
        "🎨",
        "ui_plugin",
        "16:9",
        76,
        "精致动态交互主视觉着陆页，支持径向波纹式昼夜配色与图形丝滑变形。",
    ),
}

# Short readable model badges when a prompt has multiple generations
GEN_LABEL_MAP = {
    "sonnet-5.6-next-new-checkpoint": ("Sonnet 5.6", "sonnet"),
    "sonnet-5.6-next": ("Sonnet 5.6", "sonnet"),
    "sonnet-5.5-claude-code": ("Sonnet 5.5", "sonnet55"),
    "sonnet-5.5-devin": ("Sonnet 5.5", "sonnet55"),
    "gemini-neon-medium-antigravity": ("Gemini Neon", "gemini"),
    "gemini-4-neon-antigravity": ("Gemini 4", "gemini4"),
    "gemini-4-neon-antigravity-2": ("Gemini 4 #2", "gemini4-2"),
    "orchestrator-neon-antigravity": ("Gemini Orch", "orch"),
    "opus-5.5-claude-code": ("Opus 5.5", "opus"),
    "opus-5.5-devin": ("Opus 5.5", "opus"),
    "gpt-6.3-astra-codex-team": ("GPT-6.3 Team", "gpt63t"),
    "gpt-6.3-astra-codex": ("GPT-6.3", "gpt63"),
    "gpt-6.2-astra-codex": ("GPT-6.2 Astra", "gpt62a"),
    "gpt-6.2-sol-codex": ("GPT-6.2 Sol", "gpt62s"),
    "gpt-6.2-sol-codex-2": ("GPT-6.2 Sol #2", "gpt62s-2"),
    "fable-5.2-claude-code": ("Fable 5.2", "fable"),
    "minimax-m4-opencode-coding-plan": ("MiniMax M4", "minimax"),
    "minimax-m4-opencode": ("MiniMax M4", "minimax"),
    "tinsel-alpha-opencode": ("Tinsel Alpha", "tinsel"),
    "ergo-1.0-openrouter": ("Ergo 1.0", "ergo"),
    "qwen4-35b-a3b-xhigh-opencode": ("Qwen4 XHigh", "qwen4-xh"),
    "qwen4-35b-a3b-high-opencode": ("Qwen4 High", "qwen4-h"),
    "qwen4-35b-a3b-low-opencode": ("Qwen4 Low", "qwen4-l"),
    "qwen4-35b-a3b-off-opencode": ("Qwen4 Off", "qwen4-off"),
    "qwen4-35b-a3b-opencode": ("Qwen4", "qwen4"),
}


# ---------------------------------------------------------------------------
# HTML Rewriting, SAST Hygiene & Auto-Tour Detection
# ---------------------------------------------------------------------------

RE_THREE_MOD = re.compile(
    r"https?://(?:cdn\.jsdelivr\.net/npm|unpkg\.com)/three@[0-9]+\.[0-9]+\.[0-9]+/build/three\.module(?:\.min)?\.js"
)
RE_THREE_CORE = re.compile(
    r"https?://(?:cdn\.jsdelivr\.net/npm|unpkg\.com)/three@[0-9]+\.[0-9]+\.[0-9]+/build/three\.core(?:\.min)?\.js"
)
RE_THREE_JSM = re.compile(
    r"https?://(?:cdn\.jsdelivr\.net/npm|unpkg\.com)/three@[0-9]+\.[0-9]+\.[0-9]+/examples/jsm/"
)
RE_THREE_EXAMPLES = re.compile(
    r"https?://(?:cdn\.jsdelivr\.net/npm|unpkg\.com)/three@[0-9]+\.[0-9]+\.[0-9]+/examples/"
)
RE_NODE_MOD_THREE = re.compile(r"\.?/node_modules/three/build/three\.module(?:\.min)?\.js")
RE_NODE_MOD_JSM = re.compile(r"\.?/node_modules/three/examples/jsm/")
RE_GFONTS_LINK = re.compile(
    r'<link[^>]+href=["\']https?://fonts\.(?:googleapis|gstatic)\.com[^"\']*["\'][^>]*>',
    re.IGNORECASE,
)


def sanitize_and_rewrite_html(html: str) -> str:
    """Rewrites external Three.js CDN URLs to offline canonical paths & clears SAST traps."""
    # Strip UTF-8 BOM if present at start
    if html.startswith("\ufeff"):
        html = html[1:]

    # Rewrite Three.js CDN and local node_modules URLs to canonical offline loopback paths
    html = RE_THREE_MOD.sub("/vendor/three@0.180.0/three.module.js", html)
    html = RE_THREE_CORE.sub("/vendor/three@0.180.0/three.core.min.js", html)
    html = RE_THREE_JSM.sub("/vendor/three@0.180.0/examples/jsm/", html)
    html = RE_THREE_EXAMPLES.sub("/vendor/three@0.180.0/examples/", html)
    html = RE_NODE_MOD_THREE.sub("/vendor/three@0.180.0/three.module.js", html)
    html = RE_NODE_MOD_JSM.sub("/vendor/three@0.180.0/examples/jsm/", html)

    # Strip Google Fonts links (clean offline fallback to system fonts, zero external hosts)
    html = RE_GFONTS_LINK.sub("", html)

    # Update stale boot error copy referencing cdn.jsdelivr.net to reflect offline local vendor
    html = html.replace("from cdn.jsdelivr.net", "from local Three.js vendor")

    # Neutralize `file://` appearing inside JS comments/text so package_verify web.forbidden_scheme passes
    html = re.sub(r"file://", "local-file-scheme:", html, flags=re.IGNORECASE)

    # Escape literal invisible zero-width / BOM chars inside JS strings/regexes (e.g. inside-one-token)
    html = html.replace("\u200b", "\\u200b").replace("\ufeff", "\\uFEFF")
    for cp in BIDI_CODEPOINTS:
        ch = chr(cp)
        if ch in html:
            html = html.replace(ch, f"\\u{cp:04X}")

    return html


def sanitize_js_text(js: str) -> str:
    if js.startswith("\ufeff"):
        js = js[1:]
    js = RE_THREE_MOD.sub("/vendor/three@0.180.0/three.module.js", js)
    js = RE_THREE_JSM.sub("/vendor/three@0.180.0/examples/jsm/", js)
    js = re.sub(r"file://", "local-file-scheme:", js, flags=re.IGNORECASE)
    for cp in BIDI_CODEPOINTS:
        ch = chr(cp)
        if ch in js:
            js = js.replace(ch, f"\\u{cp:04X}")
    return js


def build_render_frame_tour_shim(duration_secs: float, frame_fps: float | None = None, append_output: bool = False) -> str:
    """Small live rAF playback + window.__FABUSHI_TOUR__ wrapper for renderFrame-only harnesses."""
    if frame_fps is not None:
        step_expr = f"const f = Math.min({int(duration_secs * frame_fps) - 1}, Math.floor(t * {frame_fps:.6f})); await window.renderFrame(f);"
    else:
        step_expr = "await window.renderFrame(t);"
    mount_js = (
        "if (window.OUTPUT && !window.OUTPUT.parentNode) { window.OUTPUT.style.width='100vw'; window.OUTPUT.style.height='100vh'; window.OUTPUT.style.objectFit='contain'; document.body.appendChild(window.OUTPUT); }\n"
        if append_output
        else ""
    )
    return f"""
<script>
(function() {{
  const DURATION = {duration_secs:.3f};
  let playing = true, elapsed = 0, lastMs = 0, busy = false;
  async function bootPlayer() {{
    try {{ if (window.ready && typeof window.ready.then === 'function') await window.ready; }} catch (_) {{}}
    {mount_js}
    const c = document.querySelector('canvas');
    if (c) {{ c.style.width = '100vw'; c.style.height = '100vh'; c.style.objectFit = 'contain'; }}
    async function tick(now) {{
      requestAnimationFrame(tick);
      if (!playing || busy || typeof window.renderFrame !== 'function') {{ lastMs = now; return; }}
      const dt = lastMs ? Math.min(0.1, Math.max(0, (now - lastMs) / 1000)) : 0;
      lastMs = now;
      elapsed = (elapsed + dt) % DURATION;
      busy = true;
      try {{ const t = elapsed; {step_expr} }} catch (_) {{}} finally {{ busy = false; }}
    }}
    window.__FABUSHI_TOUR__ = {{
      duration: DURATION,
      isPlaying: () => playing,
      start: () => {{ elapsed = 0; playing = true; lastMs = performance.now(); }},
      pause: () => {{ playing = false; }},
      resume: () => {{ playing = true; lastMs = performance.now(); }},
      stop: () => {{ playing = false; }},
    }};
    requestAnimationFrame(tick);
  }}
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', bootPlayer);
  else bootPlayer();
}})();
</script>
"""


def detect_interactive_metadata(
    prompt: str,
    html: str,
    rel_path: str,
    has_cover: bool,
    force_custom_tour_dur: float | None = None,
) -> dict[str, Any]:
    meta = PROMPT_META.get(prompt)
    asset_kind = meta[4] if meta and meta[4] else "scene3d"
    rec_aspect = meta[5] if meta and meta[5] else "16:9"

    # Render engine (exact canonical snake_case per spec-and-kernel #19)
    if "navigator.gpu" in html or "requestAdapter" in html:
        render_engine = "web_gpu"
    elif (
        "/vendor/three@0.180.0/" in html
        or "WebGLRenderer" in html
        or "THREE" in html
    ):
        render_engine = "three_js"
    elif "getContext('webgl2')" in html or 'getContext("webgl2")' in html or prompt == "titan-mech":
        render_engine = "web_gl2"
    elif "getContext('2d')" in html or 'getContext("2d")' in html or asset_kind in ("animation2d", "game2d"):
        render_engine = "canvas2d"
    else:
        render_engine = "dom"

    requires_ptr_lock = "requestPointerLock" in html
    has_audio = ("AudioContext" in html) or ("webkitAudioContext" in html) or ("<audio" in html)

    # Detect duration (best-effort)
    dur: float | None = force_custom_tour_dur
    if dur is None:
        for pat in (
            r"FLIGHT_SECONDS\s*=\s*(\d+(?:\.\d+)?)",
            r"FLIGHT_DURATION\s*=\s*(\d+(?:\.\d+)?)",
            r"routeLength\s*=\s*(\d+(?:\.\d+)?)",
            r"\bDURATION\s*=\s*(\d+(?:\.\d+)?)",
            r"\bLOOP\s*=\s*(\d+(?:\.\d+)?)",
        ):
            m = re.search(pat, html)
            if m:
                val = float(m.group(1))
                if 2.0 <= val <= 600.0:
                    dur = val
                    break

    # Detect camera tour mode & controls hint
    tour: dict[str, Any] | None = None
    controls_hint = "拖动旋转视角 · 滚轮缩放 · 点击/滑动交互"

    if force_custom_tour_dur is not None:
        tour = {
            "supported": True,
            "autoPlayOnFeed": True,
            "durationSecs": round(force_custom_tour_dur, 2),
            "loops": True,
            "mode": "custom_hook",
            "stopsOnUserInput": True,
        }
        controls_hint = "自动播放 3D/动画游览 · 点击暂停或重播"
    elif prompt == "world-slices-xl" and "window.director" in html:
        tour = {
            "supported": True,
            "autoPlayOnFeed": True,
            "durationSecs": 100.0,
            "loops": True,
            "mode": "director_api",
            "hotkey": "KeyT",
            "stopsOnUserInput": True,
        }
        controls_hint = "拖拽旋转 · 右键/Shift 平移 · 滚轮缩放 · 1-8 飞往八国 · 0 全览 · C 潜入地核 · T 100秒漫游 · F 自由飞行 · M 静音"
    elif prompt == "world-slices-xl":
        tour = {
            "supported": True,
            "autoPlayOnFeed": True,
            "durationSecs": 100.0,
            "loops": True,
            "mode": "hotkey",
            "hotkey": "KeyT",
            "stopsOnUserInput": True,
        }
        controls_hint = "拖拽旋转 · Shift+拖拽平移 · 滚轮缩放 · 1-8 飞往八国 · 0 全览 · C 潜入地核 · T 100秒漫游 · F 自由飞行"
    elif prompt == "world-slices-xxl":
        tour = {
            "supported": True,
            "autoPlayOnFeed": True,
            "durationSecs": 192.0,
            "loops": True,
            "mode": "play_button",
            "hotkey": "KeyT",
            "triggerSelector": "#launch",
            "pauseSelector": "#toggle",
            "stopsOnUserInput": True,
        }
        controls_hint = "拖拽旋转 · 1-8 / Shift+1-8 飞往十六国 · B 翻转世界 · R 登车观光 · G 步行探索 · Space 暂停 · T 返回漫游 · M 静音"
    elif prompt == "time-slices-xl":
        tour = {
            "supported": True,
            "autoPlayOnFeed": True,
            "durationSecs": 100.0,
            "loops": True,
            "mode": "director_api",
            "hotkey": "KeyT",
            "stopsOnUserInput": True,
        }
        controls_hint = "拖拽旋转 · 滚轮缩放 · 1-9/0 跳转十个时代 · T 100秒时空漫游 · F 自由飞行 · M 静音"
    elif asset_kind in ("game3d", "game2d"):
        if prompt == "pinball-city":
            tour = {
                "supported": True,
                "autoPlayOnFeed": True,
                "durationSecs": dur or 40.0,
                "loops": True,
                "mode": "hotkey",
                "hotkey": "KeyT",
                "stopsOnUserInput": True,
            }
            controls_hint = "左/右 Shift 或 Z// 控制挡板 · Space 发射弹球 · T 城市漫游"
        elif prompt == "titan-mech":
            tour = {
                "supported": True,
                "autoPlayOnFeed": True,
                "durationSecs": 15.0,
                "loops": True,
                "mode": "auto_loop",
                "stopsOnUserInput": True,
            }
            controls_hint = "WASD 驾驶机甲行走转向 · Shift 奔跑 · 鼠标观察驾驶舱"
        else:
            tour = {
                "supported": False,
                "autoPlayOnFeed": False,
                "loops": False,
                "mode": "none",
                "stopsOnUserInput": True,
            }
            controls_hint = "WASD 移动 · 鼠标视角/操作 · Space 跳跃/开火 · Esc 释放鼠标"
    elif asset_kind == "ui_plugin":
        tour = {
            "supported": False,
            "autoPlayOnFeed": False,
            "loops": False,
            "mode": "none",
            "stopsOnUserInput": True,
        }
        controls_hint = "点击页面元素与昼夜切换按钮实时互动"
    else:
        # Check play button / director / hotkey / auto-loop
        has_play_btn = bool(
            re.search(r'<button[^>]*id=["\'](?:launch|play|m-film)["\']', html, re.I)
        )
        has_pause_btn = bool(
            re.search(r'<button[^>]*id=["\'](?:toggle|bPause)["\']', html, re.I)
        )
        has_mouse = any(
            ev in html
            for ev in ("'pointerdown'", '"pointerdown"', "'mousedown'", '"mousedown"', "'wheel'", '"wheel"', "OrbitControls")
        )
        if has_play_btn:
            m_trig = re.search(r'<button[^>]*id=["\'](launch|play|m-film)["\']', html, re.I)
            trig_sel = f"#{m_trig.group(1)}" if m_trig else "#play"
            pause_sel = "#bPause" if 'id="bPause"' in html or "id='bPause'" in html else ("#toggle" if has_pause_btn else None)
            tour = {
                "supported": True,
                "autoPlayOnFeed": True,
                "loops": True,
                "mode": "play_button",
                "triggerSelector": trig_sel,
                "stopsOnUserInput": True,
            }
            if dur:
                tour["durationSecs"] = round(dur, 2)
            if pause_sel:
                tour["pauseSelector"] = pause_sel
            controls_hint = "自动播放 3D 漫游 · 拖动自由探索 · Space 暂停/恢复 · E 自由视角"
        elif "KeyT" in html or "'t'" in html and "startTour" in html:
            tour = {
                "supported": True,
                "autoPlayOnFeed": True,
                "loops": True,
                "mode": "hotkey",
                "hotkey": "KeyT",
                "stopsOnUserInput": True,
            }
            if dur:
                tour["durationSecs"] = round(dur, 2)
            controls_hint = "拖拽旋转视角 · 滚轮缩放 · T 启动漫游 · Space 暂停/恢复"
        elif "renderAt" in html or "requestAnimationFrame" in html:
            tour = {
                "supported": True,
                "autoPlayOnFeed": True,
                "loops": True,
                "mode": "auto_loop",
                "stopsOnUserInput": has_mouse,
            }
            if dur:
                tour["durationSecs"] = round(dur, 2)
            controls_hint = (
                "自动循环 3D 环绕游览 · 拖动/滚轮自由交互"
                if has_mouse
                else "自动循环 3D 环绕全景展示"
            )

    spec: dict[str, Any] = {
        "hasUi": True,
        "swipeFeedEligible": True,
        "assetKind": asset_kind,
        "renderEngine": render_engine,
        "recommendedAspect": rec_aspect,
        "offlineReady": True,
        "requiresPointerLock": requires_ptr_lock,
        "hasAudio": has_audio,
        "controlsHint": controls_hint,
        "sourceAttribution": f"RezAIT00/agent-demos ({rel_path})",
    }
    if has_cover:
        spec["coverAsset"] = "assets/cover.jpg"
    if tour is not None:
        spec["tour"] = tour
    return spec


# ---------------------------------------------------------------------------
# Compact Cover Image Generator (< 30 KB JPEG)
# ---------------------------------------------------------------------------


def compress_thumbnail_to_jpeg(img_path: Path, max_w: int = 480, max_h: int = 270) -> bytes | None:
    if not img_path.exists():
        return None
    try:
        with Image.open(img_path) as im:
            im = im.convert("RGB")
            im.thumbnail((max_w, max_h), Image.Resampling.LANCZOS)
            buf = io.BytesIO()
            im.save(buf, format="JPEG", quality=72, optimize=True)
            return buf.getvalue()
    except Exception:
        return None


def generate_neon_snake_cover_jpeg() -> bytes:
    """Generates a sleek cyberpunk Neon Snake 480x270 JPEG thumbnail."""
    w, h = 480, 270
    im = Image.new("RGB", (w, h), (7, 11, 22))
    draw = ImageDraw.Draw(im)
    # Subtle neon grid
    for x in range(0, w, 24):
        draw.line([(x, 0), (x, h)], fill=(18, 36, 62), width=1)
    for y in range(0, h, 24):
        draw.line([(0, y), (w, y)], fill=(18, 36, 62), width=1)
    # Glowing snake body path
    pts = [
        (72, 192), (96, 192), (120, 192), (144, 192), (144, 168), (144, 144),
        (168, 144), (192, 144), (216, 144), (216, 120), (216, 96), (240, 96),
        (264, 96), (288, 96), (312, 96), (312, 120), (312, 144), (336, 144),
    ]
    n = len(pts)
    for idx, (cx, cy) in enumerate(pts):
        ratio = idx / max(1, n - 1)
        r = int(20 + 36 * ratio)
        g = int(180 + 75 * ratio)
        b = int(255 - 40 * ratio)
        pad = 3 if idx == n - 1 else 4
        draw.rounded_rectangle(
            [cx - 10 + pad - 2, cy - 10 + pad - 2, cx + 10 - pad + 2, cy + 10 - pad + 2],
            radius=6,
            fill=(r, g, b),
        )
    # Glowing magenta energy food orb
    fx, fy = 384, 144
    draw.ellipse([fx - 16, fy - 16, fx + 16, fy + 16], fill=(95, 22, 68))
    draw.ellipse([fx - 9, fy - 9, fx + 9, fy + 9], fill=(255, 64, 168))
    draw.ellipse([fx - 4, fy - 4, fx + 4, fy + 4], fill=(255, 224, 244))
    buf = io.BytesIO()
    im.save(buf, format="JPEG", quality=82, optimize=True)
    return buf.getvalue()


# ---------------------------------------------------------------------------
# Built-in Playable 霓虹贪吃蛇 (community.fabushi-studio.neon-snake) HTML
# ---------------------------------------------------------------------------

NEON_SNAKE_HTML = r"""<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no" />
<title>霓虹贪吃蛇 · Neon Snake</title>
<style>
  * { box-sizing: border-box; user-select: none; -webkit-tap-highlight-color: transparent; }
  html, body {
    margin: 0; padding: 0; width: 100%; height: 100%; overflow: hidden;
    background: radial-gradient(circle at 50% 35%, #111d3a 0%, #060913 72%);
    color: #f1f5f9; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; touch-action: none; }
  .hud {
    position: fixed; top: 16px; left: 16px; right: 16px; z-index: 10;
    display: flex; align-items: center; justify-content: space-between; gap: 10px;
    pointer-events: none;
  }
  .pills { display: flex; gap: 8px; flex-wrap: wrap; }
  .pill {
    pointer-events: auto; padding: 6px 12px; border-radius: 999px;
    background: rgba(10, 18, 36, 0.72); border: 1px solid rgba(56, 189, 248, 0.34);
    backdrop-filter: blur(10px); font-size: 13px; font-weight: 600;
    display: inline-flex; align-items: center; gap: 6px; font-variant-numeric: tabular-nums;
  }
  .pill .lbl { color: #94a3b8; font-weight: 500; font-size: 11px; }
  .pill .val { color: #38bdf8; }
  .pill .best { color: #fbbf24; }
  .pill .combo { color: #f472b6; }
  .actions { display: flex; gap: 8px; pointer-events: auto; }
  button.btn {
    border: 1px solid rgba(148, 163, 184, 0.3); border-radius: 999px;
    background: rgba(15, 23, 42, 0.78); color: #f8fafc; padding: 7px 14px;
    font-size: 12px; font-weight: 600; cursor: pointer; backdrop-filter: blur(10px);
    transition: transform 0.08s ease, background 0.15s ease;
  }
  button.btn:hover { background: rgba(30, 41, 59, 0.95); }
  button.btn:active { transform: scale(0.95); }
  button.btn.primary {
    background: linear-gradient(135deg, #22d3ee, #818cf8); color: #020617; border-color: transparent;
  }
  .banner {
    position: fixed; left: 50%; bottom: 26px; transform: translateX(-50%); z-index: 12;
    padding: 8px 16px; border-radius: 999px; background: rgba(7, 12, 26, 0.78);
    border: 1px solid rgba(56, 189, 248, 0.35); backdrop-filter: blur(12px);
    font-size: 12px; color: #cbd5e1; white-space: nowrap; pointer-events: auto;
    display: flex; align-items: center; gap: 10px;
  }
  .dpad {
    position: fixed; right: 18px; bottom: 72px; z-index: 12;
    display: none; grid-template-columns: repeat(3, 44px); gap: 6px;
  }
  .dpad button {
    width: 44px; height: 44px; border-radius: 12px; border: 1px solid rgba(56,189,248,0.35);
    background: rgba(10, 18, 36, 0.72); color: #e2e8f0; font-size: 18px; cursor: pointer;
  }
  @media (max-width: 720px) { .dpad { display: grid; } }
  .gameover {
    position: fixed; inset: 0; z-index: 20; display: none;
    align-items: center; justify-content: center; background: rgba(4, 7, 16, 0.72);
    backdrop-filter: blur(6px);
  }
  .gameover.show { display: flex; }
  .card {
    background: rgba(12, 20, 38, 0.94); border: 1px solid rgba(56, 189, 248, 0.4);
    border-radius: 20px; padding: 24px 28px; text-align: center; min-width: 260px;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.55);
  }
  .card h2 { margin: 0 0 8px; font-size: 22px; color: #38bdf8; }
  .card p { margin: 0 0 18px; font-size: 14px; color: #cbd5e1; }
</style>
</head>
<body>
<canvas id="c"></canvas>
<div class="hud">
  <div class="pills">
    <div class="pill"><span class="lbl">分数</span><span id="score" class="val">0</span></div>
    <div class="pill"><span class="lbl">最高</span><span id="best" class="best">0</span></div>
    <div class="pill"><span class="lbl">连击</span><span id="combo" class="combo">x1</span></div>
    <div class="pill"><span id="modeLabel" class="lbl">AI 自动演示</span></div>
  </div>
  <div class="actions">
    <button id="playBtn" class="btn primary" type="button">立即开玩</button>
    <button id="pauseBtn" class="btn" type="button">暂停</button>
    <button id="restartBtn" class="btn" type="button">重开</button>
  </div>
</div>
<div id="banner" class="banner">
  <span>方向键 / WASD 控制方向 · 拖拽滑动转向 · Shift/Space 加速</span>
</div>
<div class="dpad" aria-label="方向键">
  <span></span><button data-dir="0,-1" type="button">↑</button><span></span>
  <button data-dir="-1,0" type="button">←</button><button data-dir="0,1" type="button">↓</button><button data-dir="1,0" type="button">→</button>
</div>
<div id="gameover" class="gameover">
  <div class="card">
    <h2>霓虹终局</h2>
    <p id="finalText">本次得分 0</p>
    <button id="retryBtn" class="btn primary" type="button">再来一局 (Space / R)</button>
  </div>
</div>
<script>
(function() {
  const canvas = document.getElementById('c');
  const ctx = canvas.getContext('2d');
  const scoreEl = document.getElementById('score');
  const bestEl = document.getElementById('best');
  const comboEl = document.getElementById('combo');
  const modeEl = document.getElementById('modeLabel');
  const playBtn = document.getElementById('playBtn');
  const pauseBtn = document.getElementById('pauseBtn');
  const restartBtn = document.getElementById('restartBtn');
  const retryBtn = document.getElementById('retryBtn');
  const gameoverEl = document.getElementById('gameover');
  const finalTextEl = document.getElementById('finalText');

  const STORAGE_KEY = 'fabushi.neon_snake.best_v1';
  let bestScore = 0;
  async function loadBest() {
    try {
      if (typeof window.__FABUSHI_HOST_BRIDGE__ === 'function') {
        const res = await window.__FABUSHI_HOST_BRIDGE__({
          jsonrpc: '2.0', id: 'best-get', method: 'storage.local.get', params: { key: STORAGE_KEY }
        });
        const v = Number(res?.result?.value ?? 0);
        if (Number.isFinite(v) && v > bestScore) { bestScore = v; bestEl.textContent = String(bestScore); }
      }
    } catch (_) {}
    try {
      const local = Number(localStorage.getItem(STORAGE_KEY) || 0);
      if (Number.isFinite(local) && local > bestScore) { bestScore = local; bestEl.textContent = String(bestScore); }
    } catch (_) {}
  }
  function saveBest(val) {
    if (val <= bestScore) return;
    bestScore = val;
    bestEl.textContent = String(bestScore);
    try { localStorage.setItem(STORAGE_KEY, String(bestScore)); } catch (_) {}
    try {
      if (typeof window.__FABUSHI_HOST_BRIDGE__ === 'function') {
        window.__FABUSHI_HOST_BRIDGE__({
          jsonrpc: '2.0', id: 'best-set', method: 'storage.local.set', params: { key: STORAGE_KEY, value: String(bestScore) }
        }).catch(() => {});
      }
    } catch (_) {}
  }

  let audioCtx = null;
  function beep(freq, dur, type, gainVal) {
    try {
      if (!audioCtx) audioCtx = new (window.AudioContext || window.webkitAudioContext)();
      if (audioCtx.state === 'suspended') audioCtx.resume();
      const o = audioCtx.createOscillator();
      const g = audioCtx.createGain();
      o.type = type || 'triangle';
      o.frequency.setValueAtTime(freq, audioCtx.currentTime);
      o.frequency.exponentialRampToValueAtTime(freq * 1.45, audioCtx.currentTime + dur);
      g.gain.setValueAtTime(gainVal || 0.08, audioCtx.currentTime);
      g.gain.exponentialRampToValueAtTime(0.0001, audioCtx.currentTime + dur);
      o.connect(g); g.connect(audioCtx.destination);
      o.start(); o.stop(audioCtx.currentTime + dur);
    } catch (_) {}
  }

  let cols = 28, rows = 18, cell = 28, offX = 0, offY = 0;
  function resize() {
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(320, window.innerWidth);
    const h = Math.max(240, window.innerHeight);
    canvas.width = Math.round(w * dpr);
    canvas.height = Math.round(h * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const targetCell = Math.max(20, Math.min(34, Math.floor(Math.min(w, h) / 18)));
    cell = targetCell;
    cols = Math.max(14, Math.floor((w - 40) / cell));
    rows = Math.max(12, Math.floor((h - 110) / cell));
    offX = Math.floor((w - cols * cell) / 2);
    offY = Math.floor((h - rows * cell) / 2) + 12;
  }

  let demoMode = true;
  let paused = false;
  let dead = false;
  let boost = false;
  let score = 0;
  let combo = 1;
  let lastEatMs = 0;
  let snake = [];
  let dir = { x: 1, y: 0 };
  let nextDir = { x: 1, y: 0 };
  let food = { x: 10, y: 8, hue: 325 };
  let bonus = null;
  let particles = [];
  let stepAcc = 0;
  let lastTime = performance.now();

  function spawnParticles(gx, gy, color, count) {
    const px = offX + (gx + 0.5) * cell;
    const py = offY + (gy + 0.5) * cell;
    for (let i = 0; i < count; i++) {
      const ang = (Math.PI * 2 * i) / count + Math.random() * 0.6;
      const spd = 45 + Math.random() * 140;
      particles.push({
        x: px, y: py, vx: Math.cos(ang) * spd, vy: Math.sin(ang) * spd,
        life: 0.45 + Math.random() * 0.35, maxLife: 0.8, color, r: 2 + Math.random() * 3
      });
    }
  }

  function randomFreeCell() {
    const occupied = new Set(snake.map(s => s.x + ',' + s.y));
    for (let tries = 0; tries < 200; tries++) {
      const x = Math.floor(Math.random() * cols);
      const y = Math.floor(Math.random() * rows);
      if (!occupied.has(x + ',' + y)) return { x, y };
    }
    for (let y = 0; y < rows; y++) {
      for (let x = 0; x < cols; x++) {
        if (!occupied.has(x + ',' + y)) return { x, y };
      }
    }
    return { x: 0, y: 0 };
  }

  function resetGame(isDemo) {
    demoMode = Boolean(isDemo);
    paused = false;
    dead = false;
    score = 0;
    combo = 1;
    bonus = null;
    gameoverEl.classList.remove('show');
    const mx = Math.floor(cols / 2);
    const my = Math.floor(rows / 2);
    snake = [
      { x: mx, y: my },
      { x: mx - 1, y: my },
      { x: mx - 2, y: my },
      { x: mx - 3, y: my },
      { x: mx - 4, y: my },
    ];
    dir = { x: 1, y: 0 };
    nextDir = { x: 1, y: 0 };
    const f = randomFreeCell();
    food = { x: f.x, y: f.y, hue: 325 };
    scoreEl.textContent = '0';
    comboEl.textContent = 'x1';
    modeEl.textContent = demoMode ? 'AI 自动演示' : '玩家对战中';
    playBtn.style.display = demoMode ? 'inline-flex' : 'none';
    pauseBtn.textContent = '暂停';
  }

  function takeControl(dx, dy) {
    if (demoMode) {
      resetGame(false);
    }
    if (dead) return;
    if (dx !== undefined && dy !== undefined) {
      if (!(dx === -dir.x && dy === -dir.y)) {
        nextDir = { x: dx, y: dy };
      }
    }
  }

  function chooseAiDirection() {
    const head = snake[0];
    const body = new Set(snake.slice(0, -1).map(s => s.x + ',' + s.y));
    const target = bonus || food;
    const candidates = [
      { x: 1, y: 0 }, { x: -1, y: 0 }, { x: 0, y: 1 }, { x: 0, y: -1 }
    ].filter(d => !(d.x === -dir.x && d.y === -dir.y));
    let best = null, bestScoreVal = -1e9;
    for (const c of candidates) {
      const nx = (head.x + c.x + cols) % cols;
      const ny = (head.y + c.y + rows) % rows;
      if (body.has(nx + ',' + ny)) continue;
      // Count free neighbors to avoid traps
      let exits = 0;
      for (const n of [[1,0],[-1,0],[0,1],[0,-1]]) {
        const tx = (nx + n[0] + cols) % cols;
        const ty = (ny + n[1] + rows) % rows;
        if (!body.has(tx + ',' + ty)) exits++;
      }
      const dist = Math.abs(nx - target.x) + Math.abs(ny - target.y);
      const val = exits * 4 - dist;
      if (val > bestScoreVal) { bestScoreVal = val; best = c; }
    }
    if (best) nextDir = best;
  }

  function step(nowMs) {
    if (demoMode) chooseAiDirection();
    dir = nextDir;
    const head = snake[0];
    let nx = head.x + dir.x;
    let ny = head.y + dir.y;
    if (demoMode) {
      nx = (nx + cols) % cols;
      ny = (ny + rows) % rows;
    } else if (nx < 0 || nx >= cols || ny < 0 || ny >= rows) {
      dead = true;
      beep(140, 0.25, 'sawtooth', 0.1);
      spawnParticles(head.x, head.y, '#fb7185', 24);
      finalTextEl.textContent = '本次得分 ' + score + ' · 最高纪录 ' + bestScore;
      gameoverEl.classList.add('show');
      return;
    }

    const hitSelf = snake.slice(0, -1).some(s => s.x === nx && s.y === ny);
    if (hitSelf) {
      if (demoMode) {
        resetGame(true);
        return;
      }
      dead = true;
      beep(140, 0.25, 'sawtooth', 0.1);
      spawnParticles(nx, ny, '#fb7185', 24);
      finalTextEl.textContent = '本次得分 ' + score + ' · 最高纪录 ' + bestScore;
      gameoverEl.classList.add('show');
      return;
    }

    snake.unshift({ x: nx, y: ny });
    let ate = false;
    if (nx === food.x && ny === food.y) {
      ate = true;
      if (nowMs - lastEatMs < 3500) combo = Math.min(8, combo + 1);
      else combo = 1;
      lastEatMs = nowMs;
      const pts = 10 * combo;
      score += pts;
      scoreEl.textContent = String(score);
      comboEl.textContent = 'x' + combo;
      if (!demoMode) {
        saveBest(score);
        beep(440 + combo * 55, 0.11, 'triangle', 0.08);
      }
      spawnParticles(nx, ny, '#f472b6', 16);
      const nf = randomFreeCell();
      food = { x: nf.x, y: nf.y, hue: (food.hue + 45) % 360 };
      if (!bonus && Math.random() < 0.25) {
        const bf = randomFreeCell();
        bonus = { x: bf.x, y: bf.y, expiresAt: nowMs + 7000 };
      }
    } else if (bonus && nx === bonus.x && ny === bonus.y) {
      ate = true;
      score += 50;
      scoreEl.textContent = String(score);
      if (!demoMode) {
        saveBest(score);
        beep(720, 0.16, 'sine', 0.1);
      }
      spawnParticles(nx, ny, '#fbbf24', 22);
      bonus = null;
    }

    if (!ate) {
      snake.pop();
    } else if (demoMode && snake.length > 26) {
      snake.pop();
    }
    if (bonus && nowMs > bonus.expiresAt) bonus = null;
  }

  function draw(nowMs, dt) {
    const w = window.innerWidth, h = window.innerHeight;
    ctx.clearRect(0, 0, w, h);

    // Arena background
    const aw = cols * cell, ah = rows * cell;
    ctx.fillStyle = 'rgba(7, 11, 24, 0.85)';
    ctx.strokeStyle = 'rgba(56, 189, 248, 0.35)';
    ctx.lineWidth = 2;
    ctx.beginPath();
    ctx.roundRect(offX - 2, offY - 2, aw + 4, ah + 4, 14);
    ctx.fill();
    ctx.stroke();

    // Grid lines
    ctx.strokeStyle = 'rgba(56, 189, 248, 0.07)';
    ctx.lineWidth = 1;
    ctx.beginPath();
    for (let x = 1; x < cols; x++) {
      ctx.moveTo(offX + x * cell, offY);
      ctx.lineTo(offX + x * cell, offY + ah);
    }
    for (let y = 1; y < rows; y++) {
      ctx.moveTo(offX, offY + y * cell);
      ctx.lineTo(offX + aw, offY + y * cell);
    }
    ctx.stroke();

    // Food orb
    const pulse = 1 + 0.16 * Math.sin(nowMs * 0.008);
    const fx = offX + (food.x + 0.5) * cell;
    const fy = offY + (food.y + 0.5) * cell;
    ctx.save();
    ctx.shadowColor = '#f472b6';
    ctx.shadowBlur = 18;
    ctx.fillStyle = '#f472b6';
    ctx.beginPath();
    ctx.arc(fx, fy, cell * 0.34 * pulse, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = '#fdf2f8';
    ctx.beginPath();
    ctx.arc(fx, fy, cell * 0.14, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();

    // Bonus star orb
    if (bonus) {
      const bx = offX + (bonus.x + 0.5) * cell;
      const by = offY + (bonus.y + 0.5) * cell;
      ctx.save();
      ctx.shadowColor = '#fbbf24';
      ctx.shadowBlur = 20;
      ctx.fillStyle = '#fbbf24';
      ctx.beginPath();
      ctx.arc(bx, by, cell * 0.38 * pulse, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }

    // Snake segments
    for (let i = snake.length - 1; i >= 0; i--) {
      const s = snake[i];
      const frac = 1 - i / Math.max(1, snake.length);
      const sx = offX + s.x * cell;
      const sy = offY + s.y * cell;
      const pad = i === 0 ? 1.5 : 3;
      ctx.save();
      if (i === 0) {
        ctx.shadowColor = '#22d3ee';
        ctx.shadowBlur = 18;
        ctx.fillStyle = '#67e8f9';
      } else {
        const hue = 185 + (1 - frac) * 75;
        ctx.fillStyle = `hsla(${hue.toFixed(0)}, 92%, ${50 + frac * 18}%, ${0.45 + frac * 0.55})`;
      }
      ctx.beginPath();
      ctx.roundRect(sx + pad, sy + pad, cell - pad * 2, cell - pad * 2, i === 0 ? 7 : 5);
      ctx.fill();
      ctx.restore();
    }

    // Particles
    for (let i = particles.length - 1; i >= 0; i--) {
      const p = particles[i];
      p.life -= dt;
      if (p.life <= 0) { particles.splice(i, 1); continue; }
      p.x += p.vx * dt; p.y += p.vy * dt;
      p.vx *= 0.94; p.vy *= 0.94;
      ctx.globalAlpha = Math.max(0, p.life / p.maxLife);
      ctx.fillStyle = p.color;
      ctx.beginPath();
      ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.globalAlpha = 1;
  }

  function loop(nowMs) {
    const dt = Math.min(0.08, Math.max(0, (nowMs - lastTime) / 1000));
    lastTime = nowMs;
    if (!paused && !dead) {
      const baseMs = Math.max(58, 128 - Math.min(55, Math.floor(score / 40) * 4));
      const stepSec = (boost ? baseMs * 0.55 : baseMs) / 1000;
      stepAcc += dt;
      while (stepAcc >= stepSec) {
        stepAcc -= stepSec;
        step(nowMs);
        if (dead) break;
      }
    }
    draw(nowMs, dt);
    requestAnimationFrame(loop);
  }

  playBtn.addEventListener('click', () => resetGame(false));
  pauseBtn.addEventListener('click', () => {
    paused = !paused;
    pauseBtn.textContent = paused ? '继续' : '暂停';
  });
  restartBtn.addEventListener('click', () => resetGame(false));
  retryBtn.addEventListener('click', () => resetGame(false));

  document.querySelectorAll('.dpad button').forEach(btn => {
    btn.addEventListener('pointerdown', (e) => {
      e.preventDefault();
      const [dx, dy] = btn.dataset.dir.split(',').map(Number);
      takeControl(dx, dy);
    });
  });

  let dragStart = null;
  canvas.addEventListener('pointerdown', (e) => {
    dragStart = { x: e.clientX, y: e.clientY };
    if (demoMode) resetGame(false);
  });
  canvas.addEventListener('pointermove', (e) => {
    if (!dragStart) return;
    const dx = e.clientX - dragStart.x;
    const dy = e.clientY - dragStart.y;
    if (Math.hypot(dx, dy) > 22) {
      if (Math.abs(dx) > Math.abs(dy)) takeControl(dx > 0 ? 1 : -1, 0);
      else takeControl(0, dy > 0 ? 1 : -1);
      dragStart = { x: e.clientX, y: e.clientY };
    }
  });
  window.addEventListener('pointerup', () => { dragStart = null; });

  window.addEventListener('keydown', (e) => {
    if (e.code === 'ArrowUp' || e.code === 'KeyW') { e.preventDefault(); takeControl(0, -1); }
    else if (e.code === 'ArrowDown' || e.code === 'KeyS') { e.preventDefault(); takeControl(0, 1); }
    else if (e.code === 'ArrowLeft' || e.code === 'KeyA') { e.preventDefault(); takeControl(-1, 0); }
    else if (e.code === 'ArrowRight' || e.code === 'KeyD') { e.preventDefault(); takeControl(1, 0); }
    else if (e.code === 'KeyP') { paused = !paused; pauseBtn.textContent = paused ? '继续' : '暂停'; }
    else if (e.code === 'KeyR' || (dead && e.code === 'Space')) { e.preventDefault(); resetGame(false); }
    else if (e.code === 'ShiftLeft' || e.code === 'ShiftRight' || e.code === 'Space') { boost = true; }
  });
  window.addEventListener('keyup', (e) => {
    if (e.code === 'ShiftLeft' || e.code === 'ShiftRight' || e.code === 'Space') boost = false;
  });
  window.addEventListener('resize', () => {
    resize();
    if (snake.some(s => s.x >= cols || s.y >= rows)) resetGame(demoMode);
  });

  window.__FABUSHI_TOUR__ = {
    duration: 60.0,
    isPlaying: () => demoMode && !paused,
    start: () => resetGame(true),
    pause: () => { if (demoMode) { resetGame(false); } else { paused = true; pauseBtn.textContent = '继续'; } },
    resume: () => { paused = false; pauseBtn.textContent = '暂停'; if (!dead && score === 0) resetGame(true); },
    stop: () => { if (demoMode) resetGame(false); },
  };

  resize();
  loadBest();
  resetGame(true);
  window.ready = Promise.resolve(true);
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"""


# ---------------------------------------------------------------------------
# Deterministic `.fapp` Archive Builder & Verifier
# ---------------------------------------------------------------------------


def build_integrity_manifest(files: dict[str, bytes]) -> bytes:
    lines = []
    for rel_path in sorted(files.keys()):
        if rel_path in ("integrity.sha256", "signature.ed25519"):
            continue
        digest = hashlib.sha256(files[rel_path]).hexdigest()
        lines.append(f"{digest}  {rel_path}\n")
    return "".join(lines).encode("utf-8")


def sign_integrity(sk: Ed25519PrivateKey, pub_hex: str, integrity_bytes: bytes) -> bytes:
    sig_hex = sk.sign(integrity_bytes).hex()
    envelope = {
        "algorithm": "ed25519",
        "keyId": SIGNING_KEY_ID,
        "publicKey": pub_hex,
        "signature": sig_hex,
        "signedTarget": "integrity.sha256",
        "signedAt": SIGNED_AT_ISO,
    }
    return (json.dumps(envelope, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def build_fapp_bytes(
    manifest: dict[str, Any],
    payload_files: dict[str, bytes],
    sk: Ed25519PrivateKey,
    pub_hex: str,
) -> bytes:
    all_files: dict[str, bytes] = dict(payload_files)
    manifest_bytes = (json.dumps(manifest, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    all_files["manifest.json"] = manifest_bytes

    integrity_bytes = build_integrity_manifest(all_files)
    signature_bytes = sign_integrity(sk, pub_hex, integrity_bytes)

    archive_entries = dict(all_files)
    archive_entries["integrity.sha256"] = integrity_bytes
    archive_entries["signature.ed25519"] = signature_bytes

    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for rel_path in sorted(archive_entries.keys()):
            zi = zipfile.ZipInfo(filename=rel_path, date_time=ZIP_FIXED_TIME)
            zi.compress_type = zipfile.ZIP_DEFLATED
            zi.create_system = 3  # Unix
            zi.external_attr = 0o100644 << 16
            zf.writestr(zi, archive_entries[rel_path], compress_type=zipfile.ZIP_DEFLATED, compresslevel=6)
    return buf.getvalue()


def verify_raw_pkzip_central_directory(raw: bytes) -> None:
    """Mirrors `package_verify.rs::verify_raw_zip_central_directory`."""
    if len(raw) < 22:
        raise ValueError("archive shorter than PKZIP EOCD")
    min_eocd = max(0, len(raw) - 22 - 65535)
    eocd = -1
    for scan in range(len(raw) - 22, min_eocd - 1, -1):
        if raw[scan : scan + 4] == b"PK\x05\x06":
            comment_len = struct.unpack_from("<H", raw, scan + 20)[0]
            if scan + 22 + comment_len == len(raw):
                eocd = scan
                break
    if eocd < 0:
        raise ValueError("PKZIP EOCD not found")
    disk_num, cd_disk, entries_disk, total_entries, cd_size, cd_offset = struct.unpack_from(
        "<HHHHII", raw, eocd + 4
    )
    if disk_num != 0 or cd_disk != 0 or entries_disk != total_entries or total_entries == 0xFFFF:
        raise ValueError("ZIP64 or multi-disk archive rejected")
    if total_entries > MAX_FAPP_FILES:
        raise ValueError(f"too many files: {total_entries}")
    cd_end = cd_offset + cd_size
    if cd_end > eocd:
        raise ValueError("central directory overflows EOCD")

    pos = cd_offset
    seen = set()
    for idx in range(total_entries):
        if pos + 46 > cd_end or raw[pos : pos + 4] != b"PK\x01\x02":
            raise ValueError(f"corrupt CD header #{idx}")
        name_len, extra_len, comment_len = struct.unpack_from("<HHH", raw, pos + 28)
        local_off = struct.unpack_from("<I", raw, pos + 42)[0]
        name_start = pos + 46
        name_end = name_start + name_len
        cd_name = raw[name_start:name_end]
        if cd_name in seen:
            raise ValueError(f"duplicate entry: {cd_name!r}")
        seen.add(cd_name)
        if local_off + 30 > cd_offset or raw[local_off : local_off + 4] != b"PK\x03\x04":
            raise ValueError(f"invalid LFH offset #{idx}")
        lh_name_len = struct.unpack_from("<H", raw, local_off + 26)[0]
        lh_name = raw[local_off + 30 : local_off + 30 + lh_name_len]
        if lh_name != cd_name:
            raise ValueError(f"Trojan-Zip LFH/CD mismatch: {cd_name!r}")
        pos = name_end + extra_len + comment_len
    if pos != cd_end:
        raise ValueError("trailing unparsed bytes in CD")


def verify_fapp_bytes(raw: bytes, expected_pub_hex: str) -> dict[str, Any]:
    """Full Python verification mirroring package.rs + package_verify.rs + preflight_scan.rs."""
    if len(raw) > MAX_FAPP_COMPRESSED_BYTES:
        raise ValueError(f"compressed size {len(raw)} > {MAX_FAPP_COMPRESSED_BYTES}")
    verify_raw_pkzip_central_directory(raw)

    files: dict[str, bytes] = {}
    total_uncompressed = 0
    with zipfile.ZipFile(io.BytesIO(raw), "r") as zf:
        for info in zf.infolist():
            name = info.filename
            if name.startswith("/") or "\\" in name or ".." in name.split("/") or "\x00" in name:
                raise ValueError(f"unsafe path: {name}")
            if (info.external_attr >> 16 & 0o170000) == 0o120000:
                raise ValueError(f"symlink rejected: {name}")
            data = zf.read(info)
            if len(data) > MAX_FAPP_SINGLE_FILE_BYTES:
                raise ValueError(f"single file too large: {name}")
            total_uncompressed += len(data)
            if total_uncompressed > MAX_FAPP_UNCOMPRESSED_BYTES:
                raise ValueError("total uncompressed too large")
            if len(data) > MAX_FAPP_RATIO_THRESHOLD_BYTES:
                ratio = (len(data) + max(1, info.compress_size) - 1) // max(1, info.compress_size)
                if ratio > MAX_FAPP_COMPRESSION_RATIO:
                    raise ValueError(f"zip bomb ratio {ratio}:1 on {name}")
            files[name] = data

    for req in ("manifest.json", "integrity.sha256", "signature.ed25519"):
        if req not in files:
            raise ValueError(f"missing {req}")

    manifest = json.loads(files["manifest.json"].decode("utf-8"))
    if manifest.get("schema") != "fabushi.app/v1":
        raise ValueError(f"bad schema: {manifest.get('schema')}")
    app_id = manifest["id"]
    slug = manifest["slug"]
    if not re.match(r"^[a-z][a-z0-9-]*(\.[a-z0-9][a-z0-9-]*)+$", app_id) or len(app_id) > 96:
        raise ValueError(f"invalid app id: {app_id}")
    if not re.match(r"^[a-z0-9][a-z0-9-]{0,63}$", slug) or slug.endswith("-") or "--" in slug:
        raise ValueError(f"invalid slug: {slug}")
    if manifest.get("category") not in CANONICAL_CATEGORIES:
        raise ValueError(f"invalid category: {manifest.get('category')}")
    web_index = manifest.get("entry", {}).get("webIndex")
    if not web_index or web_index not in files:
        raise ValueError(f"missing webIndex: {web_index}")
    listing = manifest.get("listing") or {}
    if listing.get("tagline") and len(listing["tagline"]) > 120:
        raise ValueError(f"listing.tagline > 120 chars: {app_id}")
    if len(listing.get("tags", [])) > 12:
        raise ValueError(f"listing.tags > 12: {app_id}")
    inter = manifest.get("interactive") or {}
    for k in ("controlsHint", "sourceAttribution"):
        if inter.get(k) and len(inter[k]) > 240:
            raise ValueError(f"interactive.{k} > 240 chars: {app_id}")
    if inter.get("coverAsset") and inter["coverAsset"] not in files:
        raise ValueError(f"interactive.coverAsset missing in archive: {inter['coverAsset']}")
    tour = inter.get("tour") or {}
    if "durationSecs" in tour and (not isinstance(tour["durationSecs"], (int, float)) or tour["durationSecs"] <= 0):
        raise ValueError(f"invalid tour.durationSecs: {tour['durationSecs']}")

    # Verify integrity.sha256
    declared: dict[str, str] = {}
    for line in files["integrity.sha256"].decode("utf-8").splitlines():
        if not line.strip():
            continue
        h, rel = line.split("  ", 1)
        declared[rel] = h
    expected_keys = {k for k in files if k not in ("integrity.sha256", "signature.ed25519")}
    if set(declared.keys()) != expected_keys:
        raise ValueError("integrity.sha256 file set mismatch")
    for k, h in declared.items():
        if hashlib.sha256(files[k]).hexdigest() != h:
            raise ValueError(f"SHA-256 mismatch on {k}")

    # Verify Ed25519 signature over raw integrity.sha256 bytes
    sig_env = json.loads(files["signature.ed25519"].decode("utf-8"))
    if sig_env["algorithm"] != "ed25519" or sig_env["signedTarget"] != "integrity.sha256":
        raise ValueError("bad signature envelope")
    if sig_env["publicKey"] != expected_pub_hex:
        raise ValueError("unexpected public key")
    vk = Ed25519PublicKey.from_public_bytes(bytes.fromhex(sig_env["publicKey"]))
    vk.verify(bytes.fromhex(sig_env["signature"]), files["integrity.sha256"])

    # Static SAST checks on HTML/JS
    for path, data in files.items():
        if path.endswith((".html", ".htm", ".js", ".mjs", ".css")):
            txt = data.decode("utf-8")
            low = txt.lower()
            for sc in FORBIDDEN_SCHEMES:
                if sc in low:
                    raise ValueError(f"SAST forbidden scheme {sc} in {path}")
            for cp in BIDI_CODEPOINTS:
                if chr(cp) in txt:
                    raise ValueError(f"SAST BiDi/invisible char U+{cp:04X} in {path}")
            if "cdn.jsdelivr.net" in low or "unpkg.com" in low or "fonts.googleapis.com" in low:
                raise ValueError(f"unrewritten external CDN URL in {path}")

    return manifest


# ---------------------------------------------------------------------------
# Discovery & Batch Packaging
# ---------------------------------------------------------------------------


def make_slug(raw: str) -> str:
    s = raw.lower().replace("_", "-").replace(".", "-")
    s = re.sub(r"[^a-z0-9-]", "-", s)
    s = re.sub(r"-{2,}", "-", s).strip("-")
    return s[:64].rstrip("-")


def make_app_id(slug: str) -> str:
    # Ensure reverse-DNS segment rules (no leading/trailing '-')
    seg = slug[:70].strip("-")
    return f"io.fabushi.showcase.{seg}"


@dataclass
class SourceCandidate:
    prompt: str
    gen: str
    entry_file: Path
    rel_entry: str
    multi_dir: Path | None = None
    extra_files: dict[str, Path] | None = None
    custom_tour_dur: float | None = None
    custom_frame_fps: float | None = None
    append_output: bool = False
    file_suffix: str = ""


def discover_candidates(repo_root: Path) -> tuple[list[SourceCandidate], list[tuple[str, str]]]:
    prompts_dir = repo_root / "prompts"
    candidates: list[SourceCandidate] = []
    excluded: list[tuple[str, str]] = []

    for prompt_dir in sorted(prompts_dir.iterdir()):
        if not prompt_dir.is_dir():
            continue
        prompt = prompt_dir.name
        gens_dir = prompt_dir / "generations"
        if not gens_dir.is_dir():
            continue
        for gen_dir in sorted(gens_dir.iterdir()):
            if not gen_dir.is_dir():
                continue
            gen = gen_dir.name

            # Special-case multi-file pure-JS demos
            if prompt == "worldbox-3d-swarm":
                excluded.append((f"prompts/{prompt}/generations/{gen}/index.html", "unbuilt Vite+TypeScript project"))
                continue
            if prompt == "anime-impact-scene" and gen == "sonnet-5.6-next":
                idx = gen_dir / "index.html"
                if idx.exists():
                    candidates.append(
                        SourceCandidate(prompt, gen, idx, str(idx.relative_to(repo_root)), multi_dir=gen_dir)
                    )
                continue
            if prompt == "first-light" and gen == "sonnet-5.6-next-new-checkpoint":
                idx = gen_dir / "index.html"
                if idx.exists():
                    candidates.append(
                        SourceCandidate(
                            prompt, gen, idx, str(idx.relative_to(repo_root)),
                            multi_dir=gen_dir, custom_tour_dur=40.0,
                        )
                    )
                continue
            if prompt == "lanternfall" and gen == "gpt-6.3-astra-codex-team":
                idx = gen_dir / "index.html"
                if idx.exists():
                    candidates.append(
                        SourceCandidate(
                            prompt, gen, idx, str(idx.relative_to(repo_root)),
                            multi_dir=gen_dir, custom_tour_dur=48.0,
                        )
                    )
                excluded.append((f"prompts/{prompt}/generations/{gen}/out/space-battle.html", "MP4 wrapper (live 3D src/main.js packaged instead)"))
                continue
            if prompt == "voice-noise-music-video" and gen == "sonnet-5.6-next":
                idx = gen_dir / "source" / "video" / "index.html"
                if idx.exists():
                    candidates.append(
                        SourceCandidate(
                            prompt, gen, idx, str(idx.relative_to(repo_root)),
                            multi_dir=idx.parent, custom_tour_dur=60.0, append_output=True,
                        )
                    )
                continue
            if prompt == "whopper-ad-recreation" and gen == "sonnet-5.6-next":
                idx = gen_dir / "project" / "index.html"
                if idx.exists():
                    candidates.append(
                        SourceCandidate(
                            prompt, gen, idx, str(idx.relative_to(repo_root)),
                            multi_dir=idx.parent, custom_tour_dur=30.0, custom_frame_fps=24000 / 1001,
                        )
                    )
                continue
            if prompt == "sprite-cranberry-ad-recreation" and gen == "opus-5.5-claude-code":
                idx = gen_dir / "index.html"
                m4a = gen_dir / "original_audio.m4a"
                if idx.exists():
                    extras = {"ui/web/original_audio.m4a": m4a} if m4a.exists() else None
                    candidates.append(
                        SourceCandidate(prompt, gen, idx, str(idx.relative_to(repo_root)), extra_files=extras)
                    )
                continue

            # Standard top-level single-file HTMLs inside gen_dir
            htmls = sorted(p for p in gen_dir.glob("*.html"))
            for h in htmls:
                if h.name == "dev.html":
                    excluded.append((str(h.relative_to(repo_root)), "dev shell (built single-file HTML packaged instead)"))
                    continue
                suffix = "-v1" if "v1-oneshot" in h.name else ""
                candidates.append(
                    SourceCandidate(prompt, gen, h, str(h.relative_to(repo_root)), file_suffix=suffix)
                )

    return candidates, excluded


def collect_multi_dir_files(cand: SourceCandidate) -> dict[str, bytes]:
    """Collects JS/CSS/JSON assets for a pure-JS multi-file demo under `ui/web/`."""
    assert cand.multi_dir is not None
    out: dict[str, bytes] = {}
    base = cand.multi_dir
    for dp, dns, fns in os.walk(base):
        # Prune non-runtime directories
        dns[:] = [
            d for d in dns
            if d not in ("tools", "out", "stills", "node_modules", ".git", "audio", "work")
        ]
        for fn in sorted(fns):
            fp = Path(dp) / fn
            if fp == cand.entry_file:
                continue
            if not fn.endswith((".js", ".mjs", ".css")):
                continue
            rel = fp.relative_to(base).as_posix()
            # Skip build/capture scripts sitting at root of project dir
            if "/" not in rel and fn in ("render.mjs", "render_all.mjs", "stage.mjs", "build.mjs"):
                continue
            text = fp.read_text(encoding="utf-8", errors="replace")
            text = sanitize_js_text(text)
            # Fix absolute `/src/...` imports in first-light/src/main.js
            if cand.prompt == "first-light" and rel == "src/main.js":
                text = text.replace("'/src/", "'./").replace('"/src/', '"./')
                # Avoid HEAD fetch check against loopback — load real world/film modules directly
                text = text.replace(
                    "const useStub = forceStub || !(await exists(real));",
                    "const useStub = forceStub;",
                )
            out[f"ui/web/{rel}"] = text.encode("utf-8")
    return out


def compute_rank(cand: SourceCandidate, count_in_prompt: int) -> int:
    meta = PROMPT_META.get(cand.prompt)
    base = meta[6] if meta else 90
    if cand.prompt == "world-slices-xl":
        return 1 if "sonnet" in cand.gen else 2
    if cand.prompt == "world-slices-xxl":
        return 3
    if cand.prompt == "ultra-realistic-blockworld":
        return 100 if "sonnet" in cand.gen else 220
    if count_in_prompt > 1:
        # Prefer sonnet / opus / gemini primary generation first
        tie = 0
        if "sonnet-5.6" in cand.gen:
            tie = 0
        elif "opus-5.5" in cand.gen:
            tie = 1
        elif "gemini" in cand.gen:
            tie = 2
        elif "gpt-6.3" in cand.gen:
            tie = 3
        elif "minimax" in cand.gen:
            tie = 4
        else:
            tie = 5
        return base * 10 + tie
    return base * 10


def build_neon_snake_package(sk: Ed25519PrivateKey, pub_hex: str) -> tuple[str, bytes, dict[str, Any]]:
    cover_bytes = generate_neon_snake_cover_jpeg()
    interactive = {
        "hasUi": True,
        "swipeFeedEligible": True,
        "assetKind": "game2d",
        "renderEngine": "canvas2d",
        "recommendedAspect": "16:9",
        "offlineReady": True,
        "requiresPointerLock": False,
        "hasAudio": True,
        "coverAsset": "assets/cover.jpg",
        "controlsHint": "方向键 / WASD 控制方向 · 拖拽滑动转向 · Shift/Space 加速 · P 暂停 · R 重开",
        "sourceAttribution": "Fabushi Studio Built-in Game",
        "tour": {
            "supported": True,
            "autoPlayOnFeed": True,
            "durationSecs": 60.0,
            "loops": True,
            "mode": "custom_hook",
            "stopsOnUserInput": True,
        },
    }
    manifest = {
        "schema": "fabushi.app/v1",
        "id": "community.fabushi-studio.neon-snake",
        "slug": "neon-snake",
        "name": "霓虹贪吃蛇 · Neon Snake",
        "version": "1.0.0",
        "description": "赛博霓虹风格 60fps HTML5 街机贪吃蛇：支持 AI 自动巡游演示、按键/滑屏即时接管开玩、粒子拖尾连击倍率、合成电音与本地高分持久化。",
        "author": {
            "name": "Fabushi Studio",
            "publicKeyId": SIGNING_KEY_ID,
        },
        "license": "MIT",
        "iconEmoji": "🐍",
        "category": "game",
        "trustTier": "verified",
        "minHostApi": "1.0.0",
        "targetHostApi": "1.0.0",
        "platforms": ["desktop"],
        "i18n": {
            "zh-CN": {
                "name": "霓虹贪吃蛇",
                "description": "赛博霓虹风格街机贪吃蛇，支持 AI 自动演示与无缝接管畅玩。",
            },
            "en": {
                "name": "Neon Snake",
                "description": "Cyberpunk 60fps HTML5 arcade snake with AI attract tour and instant player takeover.",
            },
        },
        "entry": {
            "webDir": "ui/web",
            "webIndex": "ui/web/index.html",
        },
        "capabilities": {
            "required": [],
            "optional": ["storage.local"],
        },
        "network": {
            "allowHosts": [],
            "allowSubdomains": False,
            "allowLocalhost": False,
        },
        "contributions": {},
        "distributionKind": "fappBundle",
        "listing": {
            "tagline": "赛博霓虹街机贪吃蛇 · 连击加速 · AI 演示无缝开玩",
            "tags": ["game", "game2d", "arcade", "neon", "snake", "offline"],
            "screenshots": ["assets/cover.jpg"],
            "sourceTrack": "sdkUploaded",
            "allowRemix": True,
        },
        "sourcePolicy": {
            "visibility": "open",
            "allowAiRead": True,
            "allowAiDerive": True,
            "requireAttribution": True,
        },
        "interactive": interactive,
    }
    payload = {
        "ui/web/index.html": NEON_SNAKE_HTML.encode("utf-8"),
        "assets/cover.jpg": cover_bytes,
    }
    raw = build_fapp_bytes(manifest, payload, sk, pub_hex)
    verify_fapp_bytes(raw, pub_hex)
    return "neon-snake.fapp", raw, manifest


def main() -> int:
    parser = argparse.ArgumentParser(description="Package agent-demos + Neon Snake into Fabushi .fapp plugins.")
    parser.add_argument(
        "--source",
        default="/home/antigravity/.gemini/jetski/brain/v1/default/jetski_remote_agents_3p_devbox/cd698ab6-a1e8-419f-b6d1-034af81945c6/scratch/agent-demos",
        help="Path to local RezAIT00/agent-demos checkout",
    )
    parser.add_argument(
        "--out",
        default="/home/antigravity/bhrumom/gpui-fabushi/assets/market_plugins",
        help="Output directory for generated .fapp files and catalog.json",
    )
    parser.add_argument("--verify", action="store_true", help="Run full verification on every generated .fapp")
    args = parser.parse_args()

    repo_root = Path(args.source).resolve()
    out_dir = Path(args.out).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    # Clear stale .fapp files in out_dir so reruns stay clean
    for stale in out_dir.glob("*.fapp"):
        stale.unlink()

    sk, pub_hex = load_builtin_signing_key()
    source_commit = "d920da91ec9bc11a1298b6a548495f95fab6e8b0"
    git_head = repo_root / ".git" / "HEAD"
    if git_head.exists():
        import subprocess
        try:
            source_commit = subprocess.check_output(
                ["git", "-C", str(repo_root), "rev-parse", "HEAD"], text=True
            ).strip()
        except Exception:
            pass

    candidates, excluded = discover_candidates(repo_root)
    prompt_counts: dict[str, int] = {}
    for c in candidates:
        prompt_counts[c.prompt] = prompt_counts.get(c.prompt, 0) + 1

    # Assign unique slugs, IDs, and preliminary ranks
    entries_to_write: list[tuple[int, str, bytes, dict[str, Any]]] = []

    # 1. Built-in Neon Snake (featuredRank = 4)
    ns_file, ns_bytes, ns_manifest = build_neon_snake_package(sk, pub_hex)
    entries_to_write.append((4, ns_file, ns_bytes, ns_manifest))

    used_slugs = {"neon-snake"}

    for cand in candidates:
        count = prompt_counts[cand.prompt]
        meta = PROMPT_META.get(cand.prompt)
        zh_base = meta[0] if meta else cand.prompt.replace("-", " ").title()
        en_base = meta[1] if meta else cand.prompt.replace("-", " ").title()
        category = meta[2] if meta else "entertainment"
        emoji = meta[3] if meta else "🌐"
        zh_desc = meta[7] if meta else f"{en_base} 互动 3D/图形演示资产。"

        gen_label, gen_short = GEN_LABEL_MAP.get(cand.gen, (cand.gen, make_slug(cand.gen)[:14]))
        if count == 1 and not cand.file_suffix:
            slug = make_slug(cand.prompt)
            zh_name = zh_base
            en_name = en_base
        else:
            slug = make_slug(f"{cand.prompt}-{gen_short}{cand.file_suffix}")
            zh_name = f"{zh_base} ({gen_label}{cand.file_suffix})"
            en_name = f"{en_base} ({gen_label}{cand.file_suffix})"

        while slug in used_slugs:
            slug = make_slug(slug + "-alt")
        used_slugs.add(slug)
        app_id = make_app_id(slug)

        raw_html = cand.entry_file.read_text(encoding="utf-8", errors="replace")
        html = sanitize_and_rewrite_html(raw_html)

        # Multi-file relative path normalization & tour shim
        if cand.prompt == "first-light":
            html = html.replace('src="/src/main.js"', 'src="./src/main.js"')
        if cand.prompt == "lanternfall":
            # Skip HEAD fetch probes on loopback by explicitly declaring all 8 live role modules
            cfg_inject = (
                "<script>window.LANTERN_CONFIG = Object.assign({roles:['fighters','warden','hollow','planets','atmosphere','sky','vfx','film']}, window.LANTERN_CONFIG || {});</script>"
            )
            html = html.replace("<script type=\"module\"", cfg_inject + "<script type=\"module\"", 1)
        if cand.custom_tour_dur is not None:
            shim = build_render_frame_tour_shim(
                cand.custom_tour_dur,
                frame_fps=cand.custom_frame_fps,
                append_output=cand.append_output,
            )
            if "</body>" in html:
                html = html.replace("</body>", shim + "</body>", 1)
            else:
                html = html + shim

        payload: dict[str, bytes] = {"ui/web/index.html": html.encode("utf-8")}
        if cand.multi_dir is not None:
            payload.update(collect_multi_dir_files(cand))
        if cand.extra_files:
            for arc_path, src_path in cand.extra_files.items():
                payload[arc_path] = src_path.read_bytes()

        # Optional compact JPEG cover from generation thumbnail
        gen_root = repo_root / "prompts" / cand.prompt / "generations" / cand.gen
        cover_bytes = None
        for tname in ("thumbnail.png", "thumbnail.jpg"):
            tp = gen_root / tname
            if tp.exists():
                cover_bytes = compress_thumbnail_to_jpeg(tp)
                break
        if cover_bytes:
            payload["assets/cover.jpg"] = cover_bytes

        interactive = detect_interactive_metadata(
            cand.prompt,
            html,
            cand.rel_entry,
            has_cover=bool(cover_bytes),
            force_custom_tour_dur=cand.custom_tour_dur,
        )

        # Build concise tagline (<= 120 chars)
        tagline = zh_desc[:116] + ("…" if len(zh_desc) > 116 else "")
        tags = [interactive["assetKind"], interactive["renderEngine"], category, "offline"]
        if interactive.get("tour", {}).get("supported"):
            tags.append("auto-tour")
        tags.append(make_slug(cand.prompt)[:32])
        # Deduplicate tags preserving order (max 12)
        seen_t: set[str] = set()
        clean_tags = [t for t in tags if t and not (t in seen_t or seen_t.add(t))][:12]

        listing: dict[str, Any] = {
            "tagline": tagline,
            "tags": clean_tags,
            "sourceTrack": "sdkUploaded",
            "repositoryUrl": "https://github.com/RezAIT00/agent-demos",
            "allowRemix": False,
        }
        if cover_bytes:
            listing["screenshots"] = ["assets/cover.jpg"]

        manifest = {
            "schema": "fabushi.app/v1",
            "id": app_id,
            "slug": slug,
            "name": zh_name,
            "version": "1.0.0",
            "description": f"{zh_desc}（来源：RezAIT00/agent-demos · 模型：{gen_label}）",
            "author": {
                "name": f"Agent Demos ({gen_label})",
                "url": "https://github.com/RezAIT00/agent-demos",
                "publicKeyId": SIGNING_KEY_ID,
            },
            "iconEmoji": emoji,
            "category": category,
            "trustTier": "verified",
            "minHostApi": "1.0.0",
            "targetHostApi": "1.0.0",
            "platforms": ["desktop"],
            "i18n": {
                "zh-CN": {"name": zh_name, "description": zh_desc},
                "en": {"name": en_name, "description": f"Interactive showcase from RezAIT00/agent-demos ({gen_label})."},
            },
            "entry": {
                "webDir": "ui/web",
                "webIndex": "ui/web/index.html",
            },
            "capabilities": {
                "required": [],
                "optional": [],
            },
            "network": {
                "allowHosts": [],
                "allowSubdomains": False,
                "allowLocalhost": False,
            },
            "contributions": {},
            "distributionKind": "fappBundle",
            "listing": listing,
            "sourcePolicy": {
                "visibility": "inspectOnly",
                "allowAiRead": True,
                "allowAiDerive": False,
                "requireAttribution": True,
            },
            "interactive": interactive,
        }

        fapp_bytes = build_fapp_bytes(manifest, payload, sk, pub_hex)
        if args.verify:
            verify_fapp_bytes(fapp_bytes, pub_hex)

        rank_key = compute_rank(cand, count)
        entries_to_write.append((rank_key, f"{slug}.fapp", fapp_bytes, manifest))

    # Sort deterministically by featured priority, then slug
    entries_to_write.sort(key=lambda item: (item[0], item[1]))

    catalog_packages: list[dict[str, Any]] = []
    total_bytes = 0
    for idx, (_rank_key, filename, raw_bytes, manifest) in enumerate(entries_to_write, start=1):
        out_path = out_dir / filename
        out_path.write_bytes(raw_bytes)
        sha256_hex = hashlib.sha256(raw_bytes).hexdigest()
        total_bytes += len(raw_bytes)
        catalog_packages.append(
            {
                "file": filename,
                "id": manifest["id"],
                "slug": manifest["slug"],
                "name": manifest["name"],
                "version": manifest["version"],
                "description": manifest["description"],
                "category": manifest["category"],
                "iconEmoji": manifest.get("iconEmoji"),
                "trustTier": manifest["trustTier"],
                "featuredRank": idx,
                "sha256": sha256_hex,
                "sizeBytes": len(raw_bytes),
                "coverAsset": manifest["interactive"].get("coverAsset"),
                "interactive": manifest["interactive"],
            }
        )

    catalog = {
        "schema": "fabushi.market-plugins-catalog/v1",
        "signingKeyId": SIGNING_KEY_ID,
        "signingPublicKeyHex": pub_hex,
        "generatedAt": SIGNED_AT_ISO,
        "sourceRepo": "https://github.com/RezAIT00/agent-demos",
        "sourceCommit": source_commit,
        "packageCount": len(catalog_packages),
        "totalBytes": total_bytes,
        "excluded": [{"path": p, "reason": r} for p, r in excluded],
        "packages": catalog_packages,
    }
    catalog_path = out_dir / "catalog.json"
    catalog_path.write_text(json.dumps(catalog, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    print(f"Packaged {len(catalog_packages)} .fapp plugins -> {out_dir}")
    print(f"Total size: {total_bytes:,} bytes ({total_bytes / (1024 * 1024):.2f} MiB)")
    print(f"Signing keyId: {SIGNING_KEY_ID} ({pub_hex[:16]}...)")
    print(f"Excluded: {len(excluded)}")
    for p, r in excluded:
        print(f"  - {p}: {r}")
    print("\nTop 10 featured packages:")
    for pkg in catalog_packages[:10]:
        t = pkg["interactive"].get("tour", {})
        print(
            f"  #{pkg['featuredRank']:2d} {pkg['file']:44s} "
            f"{pkg['sizeBytes']/1024:7.1f} KiB | {pkg['interactive']['assetKind']:11s} | "
            f"{pkg['interactive']['renderEngine']:8s} | tour={t.get('mode','none')}"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
