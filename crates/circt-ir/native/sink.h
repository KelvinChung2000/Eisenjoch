#pragma once

#include <cstddef>
#include <cstdint>

namespace eisenjoch {

struct Text
{
    const char *data;
    size_t size;
};

struct Nets
{
    const uint32_t *data;
    size_t size;
};

struct Location
{
    Text file;
    uint32_t line;
    uint32_t column;
};

enum class UnaryOperator : uint32_t
{
    Plus,
    Negate,
    Not,
    ReduceAnd,
    ReduceOr,
    ReduceXor,
    ReduceNand,
    ReduceNor,
    ReduceXnor,
    LogicalNot
};

enum class BinaryOperator : uint32_t
{
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Power,
    And,
    Or,
    Xor,
    Xnor,
    Equal,
    NotEqual,
    CaseEqual,
    CaseNotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    LogicalAnd,
    LogicalOr,
    Implies,
    Equivalent,
    ShiftLeft,
    ShiftRight,
    ArithmeticShiftRight
};

enum class Direction : uint32_t
{
    Input,
    Output,
    InOut
};

struct Control
{
    uint32_t net;
    bool active_high;
};

struct Clock
{
    uint32_t net;
    bool rising;
};

struct AsyncLoad
{
    Control control;
    Nets value;
};

struct FlipFlop
{
    Text name;
    Clock clock;
    const Control *enable;
    const AsyncLoad *load;
    bool set_and_reset;
    Nets next;
    Nets output;
};

struct WritePort
{
    const Clock *clock;
    Nets enable;
    Nets address;
    Nets data;
};

struct Connection
{
    Text name;
    Direction direction;
    Nets nets;
};

struct Parameter
{
    Text name;
    Nets value;
    bool is_string;
};

struct Instance
{
    Text module;
    Text name;
    bool black_box;
    const Connection *connections;
    size_t connection_count;
    const Parameter *parameters;
    size_t parameter_count;
    const Parameter *attributes;
    size_t attribute_count;
};

struct Sink
{
    void *user;
    void (*diagnostic)(void *, Text);
    void (*module)(void *, Text);
    void (*locate)(void *, const Location *);
    void (*signal)(void *, Text, Nets);
    void (*input)(void *, Text, Nets);
    void (*output)(void *, Text, Nets);
    void (*connect)(void *, Nets target, Nets source);
    void (*initialise)(void *, Nets, Nets value);
    void (*unary)(void *, UnaryOperator, Nets a, bool is_signed, Nets y);
    void (*binary)(void *, BinaryOperator, Nets a, Nets b, bool a_signed, bool b_signed, Nets y);
    void (*mux)(void *, Nets when_low, Nets when_high, Nets select, Nets y);
    void (*demux)(void *, Nets word, Nets select, Nets y);
    void (*shift_down)(void *, Nets a, Nets amount, bool amount_signed, Nets y);
    void (*flip_flop)(void *, const FlipFlop *);
    void (*memory)(void *, uint32_t memory, Text name, uint32_t width, int32_t left, int32_t right);
    void (*memory_read)(void *, uint32_t memory, Nets address, Nets data);
    void (*memory_write)(void *, uint32_t memory, const WritePort *);
    void (*memory_init)(void *, uint32_t memory, uint64_t bit_offset, bool ascending, Nets data);
    void (*instance)(void *, const Instance *);
    void (*finish)(void *, uint32_t signal_count);
};

}
