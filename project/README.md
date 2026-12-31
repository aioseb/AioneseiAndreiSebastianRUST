# Minecraft CLI Client

This is a 1.18.2 Minecraft Client

For now, it only works for offline-mode servers (i.e. cracked servers and local servers)

It can: 
- get server status
- connect to servers
- read from and write to the server chat

## How to use

Run `cargo run` in the terminal and a list of instructions will be printed out.

You can now start typing commands in the chat. Here is what's displayed:

``` 
* --< Welcome to mclient! >-- *  
#status [host] : outputs server status and loads its icon as 'loaded_server_icon.png'
#connect <user> [host] : connect to a Minecraft server as 'user'
#list : prints currently online players (works while you are in the server only)
#disconnect : disconnect from the server
#quit : exits the client
[host] : <ip_addr>:<port> (default is 127.0.0.1:25565)
<user> : <player_name>
```

## Examples

### Example 1 - Reading and Writing to chat I

Here are four clients chatting with each other and with a Notchian Minecraft client
(the "official" Minecraft client)

Also, all of them see the same chat.

Anything they say will be sent as-is to the Minecraft chat server.

If they send a message with `/`, then it will be interpreted as a Minecraft command.

That means you can either send a private message to others with `/w`,
attempt to give yourself super powers with `/gamemode creative`,
or even register and log into a server if a server plugin prompts you to do that
(for example, `/register <password> <password>` and `/login <password>` from `mc.gamster.org`, a Romanian Minecraft server)

![Clients](./media/clients.png)

### Example 2 - Reading and Writing to chat II

Clients are also able to read events that happen in the game world.

For instance, they can read when a player has died, when you send and receive a whisper with the `/w` Minecraft command,
or when a player joins or leaves the server. Just to name a few.

![Messages](./media/messages.gif)

### Example 3 - Server Status Request

By using the `#status` command, you can retrieve the server description, the version it runs on and the number of currently active players.

Here is a comparison between `mclient` and a normal Minecraft client:

The commands used in order are:
- `#status` (the local server)
- `#status mc.gamster.org`
- `#status mc.hypixel.net`
- `#status play.nealminecraft.hu`
- `#status sl.extremecraft.net`

The server icon is saved as `loaded_server_icon.png` in the directory you run the program from. (it is overwritten on every `#status`)

![Servers](./media/servers.png)

### Example 4 - Print Online Players

If you have successfully connected to a server, you can see the players currently online on the server.

Here is an example where a client prints out the online players in my local server (everyone besides `Man278923` (me) is an mclient
run from this project)

![Player List](./media/list.png)

### Example 5 - Rendering Colored Text

That's right! Clients can output colored text!

Both formats are supported: legacy codes (that use this special symbol -> `§`) and JSON fields.

Since it is a CLI, those formats are converted to ANSI and thus we get colored output.

The commands used in this GIF are in the `command_block_text/` directory.

![Colored Text](./media/colored_text.gif)

## References

This project relies on the following documentation:

- https://minecraft.wiki/w/Java_Edition_protocol/Server_List_Ping (Server Status Response)
- https://minecraft.wiki/w/Java_Edition_protocol/Data_types (Data Types, such as VarInt, String and Chat)
- https://minecraft.wiki/w/Text_component_format (Text Formatting)
- https://web.archive.org/web/20241129034859/https://wiki.vg/index.php?title=Protocol&oldid=17499 (Archived Documentation - Packets used in 1.18.2)