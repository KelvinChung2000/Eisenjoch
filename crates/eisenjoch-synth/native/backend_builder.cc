#include "backend_builder.h"

#include <algorithm>
#include <map>

#include "slang/ast/ASTContext.h"
#include "slang/ast/Compilation.h"
#include "slang/ast/Expression.h"
#include "slang/ast/Statement.h"
#include "slang/ast/Symbol.h"
#include "slang/ast/expressions/Operator.h"
#include "slang/ast/symbols/AttributeSymbol.h"
#include "slang/numeric/ConstantValue.h"
#include "slang/syntax/AllSyntax.h"
#include "slang/text/SourceManager.h"

namespace ir {

Value::Value(const slang_frontend::TritVector &trits)
{
    nets.reserve(trits.size());
    for (slang_frontend::Trit trit : trits)
        nets.push_back(trit);
}

slang_frontend::TritVector Value::as_const() const
{
    std::vector<slang_frontend::Trit> trits;
    trits.reserve(size());
    for (Net net : nets)
        trits.push_back(net.as_trit());
    return trits;
}

}

namespace slang_frontend {

namespace {

static_assert(sizeof(ir::Net) == sizeof(uint32_t));

eisenjoch::Text text(std::string_view view)
{
    return {view.data(), view.size()};
}

eisenjoch::Nets nets(const ir::Value &value)
{
    return {reinterpret_cast<const uint32_t *>(value.nets.data()), value.nets.size()};
}

/// The parameters or the attributes of an instance in the form that crosses the bridge.
struct Settings
{
    std::vector<ir::Value> values;
    std::vector<eisenjoch::Parameter> converted;

    explicit Settings(std::span<const BackendGraphBuilderBase::ParameterValue> settings)
    {
        for (const auto &setting : settings)
            values.emplace_back(setting.value);
        for (size_t i = 0; i < settings.size(); i++)
            converted.push_back({text(settings[i].name), nets(values[i]), settings[i].is_string});
    }
};

/// slang evaluates text to a number, so only the expression tells them apart.
bool is_text(const ast::Symbol &owner, const ast::AttributeSymbol &attribute)
{
    const auto *syntax = attribute.getSyntax();
    if (!syntax || syntax->kind != slang::syntax::SyntaxKind::AttributeSpec)
        return attribute.getValue().isString();
    const auto *value = syntax->as<slang::syntax::AttributeSpecSyntax>().value;
    if (!value)
        return false;
    const ast::ASTContext context(*owner.getParentScope(), ast::LookupLocation::before(owner),
                                  ast::ASTFlags::NonProcedural);
    return ast::Expression::bind(*value->expr, context).isImplicitString();
}

eisenjoch::UnaryOperator unary_operator(ast::UnaryOperator op)
{
    using enum eisenjoch::UnaryOperator;
    switch (op) {
    case ast::UnaryOperator::Plus: return Plus;
    case ast::UnaryOperator::Minus: return Negate;
    case ast::UnaryOperator::BitwiseNot: return Not;
    case ast::UnaryOperator::BitwiseAnd: return ReduceAnd;
    case ast::UnaryOperator::BitwiseOr: return ReduceOr;
    case ast::UnaryOperator::BitwiseXor: return ReduceXor;
    case ast::UnaryOperator::BitwiseNand: return ReduceNand;
    case ast::UnaryOperator::BitwiseNor: return ReduceNor;
    case ast::UnaryOperator::BitwiseXnor: return ReduceXnor;
    case ast::UnaryOperator::LogicalNot: return LogicalNot;
    default: assert_invariant(false && "sv-elab lowers other unary operators");
    }
}

eisenjoch::BinaryOperator binary_operator(ast::BinaryOperator op)
{
    using enum eisenjoch::BinaryOperator;
    switch (op) {
    case ast::BinaryOperator::Add: return Add;
    case ast::BinaryOperator::Subtract: return Subtract;
    case ast::BinaryOperator::Multiply: return Multiply;
    case ast::BinaryOperator::Divide: return Divide;
    case ast::BinaryOperator::Mod: return Remainder;
    case ast::BinaryOperator::Power: return Power;
    case ast::BinaryOperator::BinaryAnd: return And;
    case ast::BinaryOperator::BinaryOr: return Or;
    case ast::BinaryOperator::BinaryXor: return Xor;
    case ast::BinaryOperator::BinaryXnor: return Xnor;
    case ast::BinaryOperator::Equality: return Equal;
    case ast::BinaryOperator::Inequality: return NotEqual;
    case ast::BinaryOperator::CaseEquality: return CaseEqual;
    case ast::BinaryOperator::CaseInequality: return CaseNotEqual;
    case ast::BinaryOperator::LessThan: return Less;
    case ast::BinaryOperator::LessThanEqual: return LessEqual;
    case ast::BinaryOperator::GreaterThan: return Greater;
    case ast::BinaryOperator::GreaterThanEqual: return GreaterEqual;
    case ast::BinaryOperator::LogicalAnd: return LogicalAnd;
    case ast::BinaryOperator::LogicalOr: return LogicalOr;
    case ast::BinaryOperator::LogicalImplication: return Implies;
    case ast::BinaryOperator::LogicalEquivalence: return Equivalent;
    case ast::BinaryOperator::LogicalShiftLeft: return ShiftLeft;
    case ast::BinaryOperator::ArithmeticShiftLeft: return ShiftLeft;
    case ast::BinaryOperator::LogicalShiftRight: return ShiftRight;
    case ast::BinaryOperator::ArithmeticShiftRight: return ArithmeticShiftRight;
    default: assert_invariant(false && "sv-elab lowers other binary operators");
    }
}

eisenjoch::Direction direction(BackendGraphBuilderBase::PortConnection::Direction direction)
{
    switch (direction) {
    case BackendGraphBuilderBase::PortConnection::kInput: return eisenjoch::Direction::Input;
    case BackendGraphBuilderBase::PortConnection::kOutput: return eisenjoch::Direction::Output;
    case BackendGraphBuilderBase::PortConnection::kInOut: return eisenjoch::Direction::InOut;
    }
    assert_invariant(false && "slang has three port directions");
}

}

std::unique_ptr<BackendGraphBuilder> BackendGraphBuilder::start_new_graph(std::string_view)
{
    return std::make_unique<BackendGraphBuilder>(sink, sources);
}

ir::Value BackendGraphBuilder::fresh(uint64_t width)
{
    assert_invariant(width <= UINT32_MAX - next_net);
    ir::Value value;
    value.reserve(width);
    for (uint64_t bit = 0; bit < width; bit++)
        value.append(ir::Net(next_net++));
    return value;
}

void BackendGraphBuilder::locate()
{
    const auto location = sources.getFullyOriginalLoc(source.start());
    if (!sources.isFileLoc(location)) {
        sink.locate(sink.user, nullptr);
        return;
    }
    const eisenjoch::Location resolved{text(sources.getFileName(location)),
                                       uint32_t(sources.getLineNumber(location)),
                                       uint32_t(sources.getColumnNumber(location))};
    sink.locate(sink.user, &resolved);
}

ir::Value BackendGraphBuilder::Unop(ast::UnaryOperator op, ir::Value a, bool a_signed, uint64_t y_width)
{
    const auto y = fresh(y_width);
    locate();
    sink.unary(sink.user, unary_operator(op), nets(a), a_signed, nets(y));
    return y;
}

ir::Value BackendGraphBuilder::Biop(ast::BinaryOperator op, ir::Value a, ir::Value b, bool a_signed, bool b_signed,
                                    uint64_t y_width)
{
    const auto y = fresh(y_width);
    locate();
    sink.binary(sink.user, binary_operator(op), nets(a), nets(b), a_signed, b_signed, nets(y));
    return y;
}

ir::Value BackendGraphBuilder::Demux(ir::Value a, ir::Value s)
{
    const auto y = fresh(a.size() << s.size());
    locate();
    sink.demux(sink.user, nets(a), nets(s), nets(y));
    return y;
}

ir::Value BackendGraphBuilder::Bwmux(ir::Value a, ir::Value b, ir::Value s)
{
    const auto y = fresh(a.size());
    locate();
    sink.mux(sink.user, nets(a), nets(b), nets(s), nets(y));
    return y;
}

ir::Value BackendGraphBuilder::select_tree(ir::Value a, const ir::Value &s)
{
    if (s.size() == 0)
        return a;
    const uint64_t half = a.size() / 2, top = s.size() - 1;
    const auto below = s.extract(0, top);
    return Mux(select_tree(a.extract(0, half), below), select_tree(a.extract(half, half), below), s[top]);
}

ir::Value BackendGraphBuilder::Bmux(ir::Value a, ir::Value s)
{
    constexpr uint64_t least_mean_repeats = 2;
    const uint64_t slots = uint64_t{1} << s.size(), width = a.size() / slots;
    const auto by_nets = [](const ir::Value &left, const ir::Value &right) {
        return std::ranges::lexicographical_compare(left, right, {}, &ir::Net::id, &ir::Net::id);
    };
    std::map<ir::Value, std::vector<uint64_t>, decltype(by_nets)> slots_by_word(by_nets);
    for (uint64_t slot = 0; slot < slots; slot++)
        slots_by_word[a.extract(slot * width, width)].push_back(slot);
    if (slots_by_word.size() * least_mean_repeats > slots)
        return select_tree(a, s);

    const auto repeats = [](const auto &entry) { return entry.second.size(); };
    const auto most_common = std::ranges::max_element(slots_by_word, {}, repeats);
    ir::Value result = most_common->first;
    for (const auto &entry : slots_by_word) {
        const auto &[word, word_slots] = entry;
        if (&entry == &*most_common)
            continue;
        auto is_selected = ir::Value(ir::Net(Trit::S0)).repeat(slots);
        for (uint64_t slot : word_slots)
            is_selected[slot] = Trit::S1;
        result = Mux(result, word, select_tree(is_selected, s).as_net());
    }
    return result;
}

ir::Value BackendGraphBuilder::Shift(ir::Value a, ir::Value s, bool s_signed, uint64_t result_width)
{
    const auto y = fresh(result_width);
    locate();
    sink.shift_down(sink.user, nets(a), nets(s), s_signed, nets(y));
    return y;
}

ir::Value BackendGraphBuilder::Shiftx(ir::Value a, ir::Value s, bool s_signed, uint64_t result_width)
{
    return Shift(a, s, s_signed, result_width);
}

ir::Value BackendGraphBuilder::Mux(ir::Value a, ir::Value b, ir::Net s)
{
    return Bwmux(a, b, s.repeat(a.size()));
}

ir::Value BackendGraphBuilder::add_placeholder_signal(uint64_t width, std::string_view name, bool public_name)
{
    const auto signal = fresh(width);
    if (public_name) {
        locate();
        sink.signal(sink.user, text(name), nets(signal));
    }
    return signal;
}

void BackendGraphBuilder::connect(ir::Value target, ir::Value source)
{
    assert_invariant(target.size() == source.size());
    locate();
    sink.connect(sink.user, nets(target), nets(source));
}

void BackendGraphBuilder::set_initialization(ir::Value signal, TritVector init_value)
{
    if (!init_value.is_fully_undef())
        sink.initialise(sink.user, nets(signal), nets(ir::Value(init_value)));
}

void BackendGraphBuilder::add_input(std::string_view name, ir::Value signal)
{
    locate();
    sink.input(sink.user, text(name), nets(signal));
}

void BackendGraphBuilder::add_output(std::string_view name, ir::Value signal)
{
    locate();
    sink.output(sink.user, text(name), nets(signal));
}

ir::Memory *BackendGraphBuilder::add_memory(std::string_view name, uint64_t width, slang::ConstantRange range)
{
    assert_invariant(width <= UINT32_MAX);
    memories.push_back(std::make_unique<BackendMemory>(memories.size()));
    locate();
    sink.memory(sink.user, memories.back()->id, text(name), uint32_t(width), range.left, range.right);
    return memories.back().get();
}

void BackendGraphBuilder::add_read_port(ir::Memory *memory, ir::Value address, ir::Value data)
{
    locate();
    sink.memory_read(sink.user, static_cast<BackendMemory *>(memory)->id, nets(address), nets(data));
}

ir::WritePort *BackendGraphBuilder::add_write_port(ir::Memory *memory, std::span<ir::WritePort *>, bool clocked,
                                                   bool clock_polarity, ir::Net clk, const ir::Value &enable,
                                                   const ir::Value &address, const ir::Value &data)
{
    const eisenjoch::Clock clock{clk.id, clock_polarity};
    const eisenjoch::WritePort port{clocked ? &clock : nullptr, nets(enable), nets(address), nets(data)};
    locate();
    sink.memory_write(sink.user, static_cast<BackendMemory *>(memory)->id, &port);
    return nullptr;
}

void BackendGraphBuilder::add_memory_init(ir::Memory *memory, uint64_t bit_offset, bool big_endian, TritVector data)
{
    const ir::Value value(data);
    sink.memory_init(sink.user, static_cast<BackendMemory *>(memory)->id, bit_offset, big_endian, nets(value));
}

void BackendGraphBuilder::emit_instance(std::string_view module, std::string_view name, bool black_box,
                                        std::span<PortConnection> ports, std::span<ParameterValue> parameters)
{
    std::vector<eisenjoch::Connection> connections;
    for (const auto &port : ports)
        connections.push_back({text(port.name), direction(port.direction), nets(port.value)});
    const Settings settings(parameters);
    const Settings attached(attributes);
    const eisenjoch::Instance instance{.module = text(module),
                                       .name = text(name),
                                       .black_box = black_box,
                                       .connections = connections.data(),
                                       .connection_count = connections.size(),
                                       .parameters = settings.converted.data(),
                                       .parameter_count = settings.converted.size(),
                                       .attributes = attached.converted.data(),
                                       .attribute_count = attached.converted.size()};
    locate();
    sink.instance(sink.user, &instance);
}

void BackendGraphBuilder::add_instance(std::string_view cell_type, std::vector<PortConnection> ports)
{
    emit_instance(cell_type, {}, false, ports, {});
}

void BackendGraphBuilder::instantiate_blackbox(std::string_view cell_type, std::string_view name,
                                               std::span<PortConnection> port_connections,
                                               std::span<ParameterValue> param_values)
{
    emit_instance(cell_type, name, true, port_connections, param_values);
}

void BackendGraphBuilder::emit_flip_flop(const eisenjoch::FlipFlop &flip_flop)
{
    locate();
    sink.flip_flop(sink.user, &flip_flop);
}

void BackendGraphBuilder::add_dual_edge_aldff(const std::string &, ir::Net, ir::Net, const ir::Value &,
                                              const ir::Value &, const ir::Value &, bool)
{
    assert_invariant(false && "sv-elab rejects dual-edge flip-flops unless a setting allows them");
}

void BackendGraphBuilder::add_dff(std::string_view name, const ir::Net clk, const ir::Value &d, const ir::Value &q,
                                  bool clk_polarity)
{
    emit_flip_flop({text(name), {clk.id, clk_polarity}, nullptr, nullptr, false, nets(d), nets(q)});
}

void BackendGraphBuilder::add_dffe(std::string_view name, const ir::Net clk, const ir::Net en, const ir::Value &d,
                                   const ir::Value &q, bool clk_polarity, bool en_polarity)
{
    const eisenjoch::Control enable{en.id, en_polarity};
    emit_flip_flop({text(name), {clk.id, clk_polarity}, &enable, nullptr, false, nets(d), nets(q)});
}

void BackendGraphBuilder::add_aldff(std::string_view name, const ir::Net clk, const ir::Net aload, const ir::Value &d,
                                    const ir::Value &q, const ir::Value &ad, bool clk_polarity, bool aload_polarity)
{
    const eisenjoch::AsyncLoad load{{aload.id, aload_polarity}, nets(ad)};
    emit_flip_flop({text(name), {clk.id, clk_polarity}, nullptr, &load, false, nets(d), nets(q)});
}

void BackendGraphBuilder::add_aldffe(std::string_view name, const ir::Net clk, const ir::Net en, const ir::Net aload,
                                     const ir::Value &d, const ir::Value &q, const ir::Value &ad, bool clk_polarity,
                                     bool en_polarity, bool aload_polarity)
{
    const eisenjoch::Control enable{en.id, en_polarity};
    const eisenjoch::AsyncLoad load{{aload.id, aload_polarity}, nets(ad)};
    emit_flip_flop({text(name), {clk.id, clk_polarity}, &enable, &load, false, nets(d), nets(q)});
}

void BackendGraphBuilder::add_dffsre(std::string_view name, const ir::Net clk, const ir::Net, const ir::Net,
                                     const ir::Net, const ir::Value &d, const ir::Value &q, bool clk_polarity, bool,
                                     bool, bool)
{
    emit_flip_flop({text(name), {clk.id, clk_polarity}, nullptr, nullptr, true, nets(d), nets(q)});
}

void transfer_attrs(NetlistContext &netlist, const ast::Symbol &from, AttributeGuard &guard)
{
    guard.set_source({from.location, from.location});
    for (const auto *attribute : netlist.compilation.getAttributes(from)) {
        if (auto value = netlist.convert_const(attribute->getValue(), attribute->location))
            guard.add({std::string(attribute->name), std::move(*value), is_text(from, *attribute)});
    }
}

void transfer_attrs(NetlistContext &, const ast::Statement &from, AttributeGuard &guard)
{
    guard.set_source(from.sourceRange);
}

void transfer_attrs(NetlistContext &, const ast::Expression &from, AttributeGuard &guard)
{
    guard.set_source(from.sourceRange);
}

}
