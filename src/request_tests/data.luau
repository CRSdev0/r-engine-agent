return function(Context)
	local Stores = game:GetService("DataStoreService")
	local Memory = game:GetService("MemoryStoreService")
	local Saves = Stores:GetDataStore("Saves")
	local Jobs = Memory:GetQueue("Jobs")
	local function Fill(Data)
		Context.SetClientProfile({ data = Data })
	end
	local A = Saves:GetAsync("a")
	print("start", A.Coins, A.Gems, (Saves:GetAsync("b")))

	-- a key the store holds is changed as the profile is (a merge), a new one is written
	Fill({ dataStores = { Saves = { global = { a = { Coins = 5 }, b = { Name = "new", List = { 1, 2, 3 } } } } } })
	local B
	A, B = Saves:GetAsync("a"), Saves:GetAsync("b")
	print("written", A.Coins, A.Gems, B.Name, #B.List)
	print("versions", #Saves:ListVersionsAsync("a"):GetCurrentPage())
	Fill({ dataStores = { Saves = { global = { a = Context.Null, never = Context.Null } } } })
	print("removed", (Saves:GetAsync("a")), (Saves:GetAsync("never")))

	-- stores no script got yet
	Fill({ dataStores = { Later = { slot = { k = 7 } } }, globalDataStore = { g = 8 }, orderedDataStores = { Wins = { global = { p = 9 } } } })
	print("later", (Stores:GetDataStore("Later", "slot"):GetAsync("k")), (Stores:GetGlobalDataStore():GetAsync("g")), (Stores:GetOrderedDataStore("Wins"):GetAsync("p")))
	Fill({ orderedDataStores = { Wins = { global = { p = Context.Null, q = 12 } } } })
	print("ordered", (Stores:GetOrderedDataStore("Wins"):GetAsync("q")), (Stores:GetOrderedDataStore("Wins"):GetAsync("p")))

	-- memory stores
	local Lobby = Memory:GetHashMap("Lobby")
	Fill({ memoryStores = { hashMaps = { Lobby = { open = true } }, sortedMaps = { Ranks = { a = { value = "x", sortKey = 5 } } }, queues = { Jobs = { "second", "third" } } } })
	local _, Sort = Memory:GetSortedMap("Ranks"):GetAsync("a")
	print("memory", (Lobby:GetAsync("open")), Sort, table.concat(Jobs:ReadAsync(2), ","))
	Fill({ memoryStores = { hashMaps = { Lobby = { open = Context.Null } } } })
	print("memory removed", (Lobby:GetAsync("open")))

	print("refused", pcall(Fill, { dataStores = { Saves = Context.Null } }))
	print("bad", pcall(Fill, { dataStores = { [""] = { global = { a = 1 } } } }))
	print("profile", Context.ClientProfile().data.dataStores.Later.slot.k)
	print("@done")
end
