local ticks = 0

function on_spawn()
    bot.chat("Hello from Lua, I am " .. bot.username())
end

function on_tick()
    ticks = ticks + 1
    if ticks % 100 == 0 then
        local x, y, z = bot.position()
        print(string.format("%s at %.1f %.1f %.1f health=%s food=%s",
            bot.username(), x, y, z, bot.health(), bot.food()))
    end
end

function on_chat(sender, message)
    if message == "!jump" then
        bot.jump()
    elseif message == "!stop" then
        bot.stop()
    elseif message:sub(1, 5) == "!goto" then
        local x, y, z = message:match("^!goto%s+(-?%d+)%s+(-?%d+)%s+(-?%d+)")
        if z then
            bot.goto(tonumber(x) or 0, tonumber(y) or 64, tonumber(z) or 0)
        end
    end
end

function on_death()
    bot.chat("I died!")
end
