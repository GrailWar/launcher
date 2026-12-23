#include <GarrysMod/Lua/Interface.h>
#include <array>
#include <cstdint>
#include <cstring>
#include <memory>
#include <new>

using namespace GarrysMod::Lua;
extern "C" {
    const char* gw_runtime_error();
    bool gw_runtime_start(const char*);
    void gw_runtime_end();
    const char* gw_runtime_path(size_t);
    int32_t gw_runtime_script(const char*, uint8_t*, size_t);
    bool gw_runtime_proof(uint8_t*, size_t);
    int32_t gw_runtime_stage(const char*, bool);
    bool gw_runtime_world();
}

static int failure(ILuaBase* lua, const char* message = nullptr) {
    lua->PushNil();
    lua->PushString(message ? message : gw_runtime_error());
    return 2;
}
static void wipe(uint8_t* bytes, size_t n) {
    volatile uint8_t* p = bytes;
    while (n--) *p++ = 0;
}

LUA_FUNCTION(GWOpen) {
    LUA->PushSpecial(SPECIAL_GLOB);
    LUA->GetField(-1, "game");
    LUA->GetField(-1, "GetIPAddress");
    if (LUA->PCall(0, 1, 0) != 0) return failure(LUA, "game.GetIPAddress failed");
    const char* address = LUA->GetString(-1);
    if (!address || !gw_runtime_start(address)) return failure(LUA);
    LUA->Pop(3);
    LUA->CreateTable();
    for (size_t i = 0; ; ++i) {
        const char* path = gw_runtime_path(i);
        if (!path) break;
        LUA->PushNumber(static_cast<double>(i + 1));
        LUA->PushString(path);
        LUA->SetTable(-3);
    }
    return 1;
}

// Return the compiled function. Compilation and all Lua stack operations stay on the game thread.
LUA_FUNCTION(GWCompile) {
    const char* file = LUA->CheckString(1);
    int32_t len = gw_runtime_script(file, nullptr, 0);
    if (len <= 0) return failure(LUA);
    auto bytes = std::unique_ptr<uint8_t[]>(new (std::nothrow) uint8_t[len]);
    if (!bytes) return failure(LUA, "out of memory");
    if (gw_runtime_script(file, bytes.get(), len) != len) return failure(LUA);
    LUA->PushSpecial(SPECIAL_GLOB);
    LUA->GetField(-1, "CompileString");
    LUA->PushString(reinterpret_cast<const char*>(bytes.get()), len);
    wipe(bytes.get(), len);
    bytes.reset();
    LUA->PushString(file);
    LUA->PushBool(false);
    if (LUA->PCall(3, 1, 0) != 0) return failure(LUA, "CompileString failed");
    return 1;
}
LUA_FUNCTION(GWStage) {
    const int32_t seconds = gw_runtime_stage(LUA->CheckString(1), LUA->GetBool(2));
    if (seconds < 0) return failure(LUA);
    LUA->PushNumber(seconds);
    return 1;
}
LUA_FUNCTION(GWProof) {
    std::array<uint8_t, 512> data{};
    if (!gw_runtime_proof(data.data(), data.size())) return failure(LUA);
    LUA->PushString(reinterpret_cast<const char*>(data.data()));
    wipe(data.data(), data.size());
    return 1;
}
LUA_FUNCTION(GWWorld) {
    if (!gw_runtime_world()) return failure(LUA);
    LUA->PushBool(true);
    return 1;
}
LUA_FUNCTION(GWClose) {
    gw_runtime_end();
    return 0;
}
GMOD_MODULE_OPEN() {
    LUA->PushSpecial(SPECIAL_GLOB);
    LUA->CreateTable();
    const auto bind = [LUA](const char* name, CFunc fn) {
        LUA->PushCFunction(fn);
        LUA->SetField(-2, name);
    };
    bind("open", GWOpen);
    bind("compile", GWCompile);
    bind("proof", GWProof);
    bind("stage", GWStage);
    bind("world", GWWorld);
    bind("close", GWClose);
    LUA->SetField(-2, "GrailWarRuntime");
    LUA->Pop();
    return 0;
}
GMOD_MODULE_CLOSE() {
    gw_runtime_end();
    return 0;
}
