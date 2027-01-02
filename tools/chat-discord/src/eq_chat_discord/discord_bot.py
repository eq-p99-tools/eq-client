"""Discord adapter for the chat bot's slash commands and scene threads."""

from __future__ import annotations

import asyncio
import logging
import random
from collections import defaultdict
from collections.abc import Awaitable, Callable

import discord
from discord import app_commands
from discord.ext import commands

from eq_chat_discord.config import Config
from eq_chat_discord.models import AgentAction
from eq_chat_discord.service import (
    ASLEEP_TEXT,
    RATE_LIMIT_REACTION,
    RATE_LIMIT_TEXT,
    SILENCE_REACTION,
    ChatService,
    MessageOutcome,
    SceneError,
)

logger = logging.getLogger(__name__)
EMPTY_ALLOWED_MENTIONS = discord.AllowedMentions.none()
SCENE_START_MESSAGE = (
    "Scene started. You are talking to a computer model here; "
    "the bot does not save what you write. Write normally in this thread to talk, "
    "or set the scene with /zone, /character, /scenario, /channel and /event. "
    "Use /scene show or /scene reset."
)


LINE_DELAY_RANGE = (0.5, 2.0)


def send_kwargs(text: str) -> dict[str, object]:
    return {"content": text, "allowed_mentions": EMPTY_ALLOWED_MENTIONS}


def line_message_text(channel: str, text: str, scene_channel: str | None) -> str:
    if scene_channel is not None and channel != scene_channel:
        return f"**{channel}:** {text}"
    return text


def action_message_text(action: AgentAction) -> str:
    return f"-# → would do: {action.do} = {action.value}"


def outcome_message_texts(outcome: MessageOutcome) -> tuple[str, ...]:
    if outcome.kind != "reply":
        return ()
    texts = [
        line_message_text(line.channel, line.text, outcome.scene_channel) for line in outcome.lines
    ]
    texts.extend(action_message_text(action) for action in outcome.actions)
    return tuple(texts)


async def send_outcome(
    channel: discord.abc.Messageable,
    outcome: MessageOutcome,
    *,
    sleep: Callable[[float], Awaitable[object]] = asyncio.sleep,
    delay: Callable[[], float] | None = None,
) -> None:
    for index, text in enumerate(outcome_message_texts(outcome)):
        if index:
            seconds = delay() if delay is not None else random.uniform(*LINE_DELAY_RANGE)
            await sleep(seconds)
        await channel.send(**send_kwargs(text))


def message_text_for_model(message: discord.Message) -> str:
    return message.clean_content


def scene_thread_name(service: ChatService) -> str:
    scene = service.options
    return f"{scene.zones[0]} — {scene.characters[0].name}"[:100]


def reaction_for_outcome(outcome: MessageOutcome) -> str | None:
    if outcome.kind == "silence":
        return SILENCE_REACTION
    if outcome.kind == "rate_limited":
        return RATE_LIMIT_REACTION
    return None


def build_bot(config: Config, service: ChatService) -> commands.Bot:
    intents = discord.Intents.none()
    intents.guilds = True
    intents.guild_messages = True
    intents.message_content = True
    bot = commands.Bot(command_prefix="!", intents=intents)
    # One answer's lines stay together in a thread, although they are sent seconds apart.
    send_locks: defaultdict[int, asyncio.Lock] = defaultdict(asyncio.Lock)

    def parent_channel_id(channel: object) -> int | None:
        if isinstance(channel, discord.Thread):
            return channel.parent_id
        if isinstance(channel, discord.abc.GuildChannel):
            return channel.id
        return None

    def command_allowed(interaction: discord.Interaction) -> bool:
        if interaction.guild_id is None or interaction.channel is None:
            return False
        parent_id = parent_channel_id(interaction.channel)
        return service.location_allowed(interaction.guild_id, parent_id)

    async def refuse(interaction: discord.Interaction, message: str) -> None:
        await interaction.response.send_message(
            message, ephemeral=True, allowed_mentions=EMPTY_ALLOWED_MENTIONS
        )

    def scene_thread_id(interaction: discord.Interaction) -> int | None:
        if isinstance(interaction.channel, discord.Thread):
            return interaction.channel.id
        return None

    async def apply_setting(
        interaction: discord.Interaction,
        action: Callable[[int], object],
        success: str,
    ) -> None:
        if not command_allowed(interaction):
            await refuse(interaction, "This command only works on the allowed server and channels.")
            return
        thread_id = scene_thread_id(interaction)
        if thread_id is None:
            await refuse(interaction, "Use this inside a scene thread.")
            return
        try:
            action(thread_id)
        except SceneError as exc:
            await refuse(interaction, str(exc))
            return
        await interaction.response.send_message(
            success, ephemeral=False, allowed_mentions=EMPTY_ALLOWED_MENTIONS
        )

    zone_choices = [app_commands.Choice(name=zone, value=zone) for zone in service.options.zones]
    character_choices = [
        app_commands.Choice(name=profile.name, value=profile.name)
        for profile in service.options.characters
    ]
    scenario_choices = [
        app_commands.Choice(name=scenario[:100], value=scenario)
        for scenario in service.options.scenarios
    ]
    channel_choices = [
        app_commands.Choice(name=channel, value=channel) for channel in service.options.channels
    ]

    @bot.event
    async def setup_hook() -> None:
        try:
            await bot.tree.sync(guild=discord.Object(id=config.guild_id))
        except discord.HTTPException as exc:
            logger.warning("slash command sync failed: %s", type(exc).__name__)

    @bot.event
    async def on_ready() -> None:
        logger.info("bot ready as %s", bot.user)

    @bot.event
    async def on_message(message: discord.Message) -> None:
        if message.author.bot or message.guild is None:
            return
        # Discord also reports a renamed thread or a pin as a message.
        if message.type not in (discord.MessageType.default, discord.MessageType.reply):
            return
        channel = message.channel
        if not isinstance(channel, discord.Thread):
            return
        text = message_text_for_model(message)
        if not text.strip():
            return
        try:
            outcome = await service.handle_message(
                guild_id=message.guild.id,
                parent_channel_id=channel.parent_id,
                thread_id=channel.id,
                author_id=message.author.id,
                author_name=message.author.display_name,
                text=text,
            )
        except Exception as exc:  # keep the event loop alive; never log message text
            logger.warning("message handling failed: %s", type(exc).__name__)
            return
        if outcome.kind == "ignored":
            return
        try:
            reaction = reaction_for_outcome(outcome)
            if reaction is not None:
                await message.add_reaction(reaction)
            elif outcome.kind == "reply":
                async with send_locks[channel.id]:
                    await send_outcome(channel, outcome)
            elif outcome.kind == "asleep":
                async with send_locks[channel.id]:
                    await channel.send(**send_kwargs(ASLEEP_TEXT))
        except discord.HTTPException as exc:
            logger.warning("discord send failed: %s", type(exc).__name__)

    scene_group = app_commands.Group(name="scene", description="Start, show or reset a scene")

    @scene_group.command(name="start", description="Open a new scene thread in this channel")
    async def scene_start(interaction: discord.Interaction) -> None:
        if not command_allowed(interaction):
            await refuse(interaction, "This command only works on the allowed server and channels.")
            return
        channel = interaction.channel
        if isinstance(channel, discord.Thread):
            await refuse(
                interaction, "Start a scene in one of the allowed channels, not in a thread."
            )
            return
        if not isinstance(channel, discord.TextChannel):
            await refuse(interaction, "A scene needs a normal text channel.")
            return
        if not service.take_rate_limit(interaction.user.id):
            await refuse(interaction, RATE_LIMIT_TEXT)
            return
        await interaction.response.defer()
        try:
            thread = await channel.create_thread(
                name=scene_thread_name(service),
                auto_archive_duration=10080,
                type=discord.ChannelType.public_thread,
            )
        except discord.HTTPException as exc:
            logger.warning("scene thread create failed: %s", type(exc).__name__)
            await interaction.followup.send(
                "Could not open a scene thread here.",
                ephemeral=True,
                allowed_mentions=EMPTY_ALLOWED_MENTIONS,
            )
            return
        service.start_scene(thread.id)
        await thread.send(**send_kwargs(SCENE_START_MESSAGE))
        await interaction.followup.send(
            f"Scene started: {thread.mention}", allowed_mentions=EMPTY_ALLOWED_MENTIONS
        )

    @scene_group.command(name="show", description="Show this scene's settings")
    async def scene_show(interaction: discord.Interaction) -> None:
        if not command_allowed(interaction):
            await refuse(interaction, "This command only works on the allowed server and channels.")
            return
        thread_id = scene_thread_id(interaction)
        if thread_id is None:
            await refuse(interaction, "Use this inside a scene thread.")
            return
        try:
            text = service.show_scene(thread_id)
        except SceneError as exc:
            await refuse(interaction, str(exc))
            return
        await interaction.response.send_message(
            text, ephemeral=True, allowed_mentions=EMPTY_ALLOWED_MENTIONS
        )

    @scene_group.command(name="reset", description="Reset this scene's settings and history")
    async def scene_reset(interaction: discord.Interaction) -> None:
        if not command_allowed(interaction):
            await refuse(interaction, "This command only works on the allowed server and channels.")
            return
        thread_id = scene_thread_id(interaction)
        if thread_id is None:
            await refuse(interaction, "Use this inside a scene thread.")
            return
        try:
            service.reset_scene(thread_id)
        except SceneError as exc:
            await refuse(interaction, str(exc))
            return
        await interaction.response.send_message(
            "Scene reset. Settings are back to defaults and history is cleared.",
            ephemeral=True,
            allowed_mentions=EMPTY_ALLOWED_MENTIONS,
        )

    bot.tree.add_command(scene_group)

    @bot.tree.command(name="zone", description="Set the zone for this scene")
    @app_commands.choices(zone=zone_choices)
    async def zone_command(interaction: discord.Interaction, zone: str) -> None:
        await apply_setting(
            interaction, lambda thread_id: service.set_zone(thread_id, zone), f"Zone set to {zone}."
        )

    @bot.tree.command(name="character", description="Set the character for this scene")
    @app_commands.choices(character=character_choices)
    async def character_command(interaction: discord.Interaction, character: str) -> None:
        await apply_setting(
            interaction,
            lambda thread_id: service.set_character(thread_id, character),
            f"Character set to {character}.",
        )

    @bot.tree.command(
        name="scenario", description="Set the scenario from the list or type your own text"
    )
    @app_commands.choices(preset=scenario_choices)
    async def scenario_command(
        interaction: discord.Interaction,
        preset: str | None = None,
        text: str | None = None,
    ) -> None:
        scenario_label = preset if preset is not None else (text or "").strip()
        await apply_setting(
            interaction,
            lambda thread_id: service.set_scenario(thread_id, preset=preset, text=text),
            f"Scenario set to {scenario_label}.",
        )

    @bot.tree.command(name="channel", description="Set the chat channel for this scene")
    @app_commands.choices(channel=channel_choices)
    async def channel_command(interaction: discord.Interaction, channel: str) -> None:
        await apply_setting(
            interaction,
            lambda thread_id: service.set_channel(thread_id, channel),
            f"Channel set to {channel}.",
        )

    @bot.tree.command(name="event", description="Add something that happens in this scene")
    async def event_command(interaction: discord.Interaction, text: str) -> None:
        if not command_allowed(interaction):
            await refuse(interaction, "This command only works on the allowed server and channels.")
            return
        thread_id = scene_thread_id(interaction)
        if thread_id is None:
            await refuse(interaction, "Use this inside a scene thread.")
            return
        try:
            event_text = service.add_event(thread_id, text)
        except SceneError as exc:
            await refuse(interaction, str(exc))
            return
        await interaction.response.send_message(
            f"**Event:** {event_text}", allowed_mentions=EMPTY_ALLOWED_MENTIONS
        )

    bot.tree.copy_global_to(guild=discord.Object(id=config.guild_id))
    return bot
