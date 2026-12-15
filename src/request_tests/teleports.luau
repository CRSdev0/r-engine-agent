return function(Context)
	local Players = game:GetService("Players")
	Players.CharacterAutoLoads = false
	local Teleport = game:GetService("TeleportService")
	local Ann = Context.Join({ identity = { name = "Ann" } })
	print("unanswered", Teleport:TeleportAsync(7, { Ann }), (Teleport:ReserveServer(7)))
	local Data
	Context.OnRequest(function(Request)
		if Request.Options then
			Data = Request.Options:GetTeleportData()
		end
	end)
	local Code, Id = Teleport:ReserveServer(7)
	print("reserved", Code, Id)
	local function Go(Label, Fields)
		local Options
		if Fields then
			Options = Instance.new("TeleportOptions")
			for Name, Value in Fields do
				Options[Name] = Value
			end
			Options:SetTeleportData({ Wave = 9 })
		end
		local Result = Teleport:TeleportAsync(7, { Ann }, Options)
		print(Label, if Result then `{Result.ClassName} {Result.PrivateServerId} {Result.ReservedServerAccessCode}` else nil)
		task.wait(6)
	end
	Go("no options", nil)
	Go("options", {})
	Go("code", { ReservedServerAccessCode = Code })
	Go("other code", { ReservedServerAccessCode = "elsewhere" })
	Go("same other code", { ReservedServerAccessCode = "elsewhere" })
	Go("id", { ReservedServerId = "guid" })
	Go("vip", { VipServerId = "vip" })
	Go("new", { ShouldReserveServer = true })
	print("data", Data.Wave, "here", Ann.Parent == Players)
	Context.Leave(Ann)
	task.wait(0.1)
	print("left", Ann.Parent == nil)
	Teleport.TeleportInitFailed:Connect(function(Player, Result, Message, PlaceId, Options)
		print("late failure", Player.Name, Result, Message, PlaceId, Options.ClassName)
	end)
	Context.FireEvent(Teleport, "TeleportInitFailed", Ann, Enum.TeleportResult.GameFull, "full", 7, Instance.new("TeleportOptions"))
	task.wait()
	print("@done")
end
