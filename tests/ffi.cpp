#include <gwp.h>
#include <array>
#include <fstream>
#include <iostream>
#include <iterator>
#include <string>
#include <vector>
#include <cstring>
static std::string load(const char* name) {
    std::ifstream file(name,std::ios::binary);
    return std::string(std::istreambuf_iterator<char>(file), {});
}
int main(int argc, char** argv) {
    if (gwp_abi() != 1 || argc != 7) {
        std::cerr << "ffi-test part sign.pub directory envelope path expected-file\n";
        return 1;
    }
    std::array<uint8_t,32> pk{};
    auto bytes=load(argv[2]);
    if(bytes.size()<64) return 2;
    for (int i=0;i<32;i++) pk[i]=static_cast<uint8_t>(std::stoi(bytes.substr(i*2,2),nullptr,16));
    if (gwp_open(argv[1], nullptr, nullptr) || std::strlen(gwp_error())==0) return 3;
    auto handle=gwp_open(argv[1], pk.data(), nullptr);
    if (!handle || gwp_verify(handle)) {std::cerr << gwp_error(); return 4;}
    auto len=gwp_index(handle,nullptr,0);
    if (len<=0 || len>16*1024*1024 || gwp_block(handle,0xffffffff,nullptr,0)!=-1) return 5;
    std::vector<uint8_t> data(static_cast<size_t>(len));
    if(gwp_index(handle,data.data(),data.size())!=len || gwp_index(handle,data.data(),data.size()-1)!=-1) return 6;
    gwp_close(handle);
    auto mount=gwp_mount(argv[3],load(argv[4]).c_str(),"development",1,pk.data(),nullptr,4);
    if(!mount) {std::cerr << gwp_error();return 7;}
    auto raw=load(argv[6]);auto size=gwp_length(mount,argv[5]);
    if(size<=0||size!=static_cast<int64_t>(raw.size())||gwp_length(mount,"../invalid")!=-1) return 8;
    data.resize(raw.size());
    if(gwp_read(mount,argv[5],0,data.data(),data.size())!=size||std::memcmp(data.data(),raw.data(),raw.size())) return 9;
    if(gwp_read(mount,argv[5],UINT64_MAX,data.data(),data.size())!=-1) return 10;
    gwp_unmount(mount);
    std::cout<<"GWP ABI 1: signature, index, bounds and read OK ("<<size<<" bytes)\n";
    return 0;
}