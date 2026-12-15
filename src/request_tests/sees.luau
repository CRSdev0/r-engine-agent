return function(Context)
	local Saves = game:GetService("DataStoreService"):GetDataStore("Saves")
	local Slot = game:GetService("DataStoreService"):GetDataStore("Saves", "slot")
	local Count = game:GetService("DataStoreService"):GetDataStore("Count")
	local Wins = game:GetService("DataStoreService"):GetOrderedDataStore("Wins")
	local Memory = game:GetService("MemoryStoreService")
	local Messaging = game:GetService("MessagingService")
	local Teleport = game:GetService("TeleportService")
	local Ann = Context.Join({ identity = { name = "Ann" } })
	local Ben = Context.Join({ identity = { name = "Ben" } })
	Saves:SetAsync("first", 1)
	Saves:SetAsync("second", 1)
	local Seen = 0
	local Given
	Context.OnRequest(function(Request)
		Seen += 1
		local Parts = { Request.Service, Request.Method, Request.Name or "-", Request.Scope or "-", Request.Key or "-" }
		if Request.Service == "TeleportService" then
			table.insert(Parts, tostring(Request.PlaceId))
			local Names = {}
			for _, Player in Request.Players or {} do
				table.insert(Names, Player.Name)
			end
			table.insert(Parts, if #Names > 0 then table.concat(Names, ",") else "-")
			if Request.Options then
				table.insert(Parts, tostring(Request.Options == Given))
			end
		end
		print(table.concat(Parts, " "))
	end)
	Saves:SetAsync("k", 1)
	Slot:GetAsync("k")
	Saves:UpdateAsync("k", function(Old)
		return Old + 1
	end)
	Count:IncrementAsync("n", 1)
	Saves:RemoveAsync("k")
	Saves:ListVersionsAsync("k")
	local Pages = Saves:ListKeysAsync("", 1)
	Pages:AdvanceToNextPageAsync()
	Wins:GetSortedAsync(true, 10)
	game:GetService("DataStoreService"):ListDataStoresAsync()
	Memory:GetHashMap("Lobby"):SetAsync("open", true, 60)
	Memory:GetSortedMap("Ranks"):GetRangeAsync(Enum.SortDirection.Ascending, 10)
	Memory:GetSortedMap("Ranks"):UpdateAsync("a", function()
		return 1
	end, 60)
	Memory:GetQueue("Jobs"):AddAsync("job", 60)
	Memory:GetQueue("Jobs"):ReadAsync(1)
	Messaging:SubscribeAsync("Topic", function() end)
	Messaging:PublishAsync("Topic", "hello")
	Teleport:ReserveServer(5)
	Given = Instance.new("TeleportOptions")
	Teleport:TeleportAsync(7, { Ann, Ben }, Given)
	local Before = Seen
	Context.OnRequest(nil)
	Saves:GetAsync("k")
	print("seen", Before, "then none", Seen)
	print("@done")
end
