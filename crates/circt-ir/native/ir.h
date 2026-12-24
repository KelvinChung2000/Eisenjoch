#pragma once

#include <cassert>
#include <cstdint>
#include <initializer_list>
#include <iterator>
#include <vector>

namespace slang_frontend {
enum Trit : uint8_t;
class TritVector;
}

namespace ir {

struct Value;

struct Net
{
    static constexpr uint32_t undefined = 2;
    static constexpr uint32_t first_signal = 3;

    uint32_t id = undefined;

    Net() = default;
    explicit Net(uint32_t id) : id(id) {}
    Net(slang_frontend::Trit trit) : id(trit) {}

    bool is_constant() const { return id < first_signal; }
    slang_frontend::Trit as_trit() const
    {
        assert(is_constant());
        return static_cast<slang_frontend::Trit>(id);
    }
    Value repeat(uint64_t width) const;

    bool operator==(const Net &) const = default;
};

struct Value
{
    std::vector<Net> nets;

    Value() = default;
    Value(Net net) : nets{net} {}
    explicit Value(std::vector<Net> nets) : nets(std::move(nets)) {}
    Value(const slang_frontend::TritVector &trits);
    Value(std::initializer_list<Net> from_msb) : nets(std::rbegin(from_msb), std::rend(from_msb)) {}
    Value(std::initializer_list<Value> from_msb)
    {
        for (auto part = std::rbegin(from_msb); part != std::rend(from_msb); ++part)
            append(*part);
    }

    uint64_t size() const { return nets.size(); }
    uint64_t width() const { return nets.size(); }
    bool empty() const { return nets.empty(); }

    Net operator[](uint64_t index) const { return nets[index]; }
    Net &operator[](uint64_t index) { return nets[index]; }
    Net msb() const { return nets.back(); }
    Net as_net() const
    {
        assert(nets.size() == 1);
        return nets[0];
    }

    Value extract(uint64_t offset, uint64_t width) const
    {
        assert(offset + width <= nets.size());
        return Value(std::vector<Net>(nets.begin() + offset, nets.begin() + offset + width));
    }
    Value extract_end(uint64_t offset) const { return extract(offset, nets.size() - offset); }
    void append(Net net) { nets.push_back(net); }
    void append(slang_frontend::Trit trit) { nets.push_back(trit); }
    void append(const Value &other) { nets.insert(nets.end(), other.nets.begin(), other.nets.end()); }
    void remove(uint64_t index, uint64_t width = 1)
    {
        nets.erase(nets.begin() + index, nets.begin() + index + width);
    }
    Value repeat(uint64_t count) const
    {
        Value result;
        result.reserve(size() * count);
        for (uint64_t i = 0; i < count; i++)
            result.append(*this);
        return result;
    }
    void extend_u0(uint64_t width, bool is_signed = false)
    {
        nets.resize(width, is_signed && !nets.empty() ? nets.back() : Net(uint32_t{0}));
    }
    void reserve(uint64_t width) { nets.reserve(width); }

    bool is_fully_const() const { return all([](Net net) { return net.is_constant(); }); }
    bool is_fully_def() const { return all([](Net net) { return net.id < Net::undefined; }); }
    bool is_fully_zero() const { return all([](Net net) { return net.id == 0; }); }
    bool is_fully_ones() const { return all([](Net net) { return net.id == 1; }); }
    bool as_bool() const
    {
        assert(is_fully_const());
        return !all([](Net net) { return net.id != 1; });
    }
    slang_frontend::TritVector as_const() const;

    auto begin() const { return nets.begin(); }
    auto end() const { return nets.end(); }

    bool operator==(const Value &) const = default;

private:
    template <typename Predicate> bool all(Predicate predicate) const
    {
        for (Net net : nets)
            if (!predicate(net))
                return false;
        return true;
    }
};

inline Value Net::repeat(uint64_t width) const
{
    return Value(std::vector<Net>(width, *this));
}

}
