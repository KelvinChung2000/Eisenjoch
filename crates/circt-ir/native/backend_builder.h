#pragma once

#include <memory>
#include <string>
#include <string_view>
#include <vector>

#include "sink.h"
#include "slang/text/SourceLocation.h"
#include "slang_frontend.h"

namespace slang_frontend {

struct BackendMemory : ir::Memory
{
    uint32_t id;

    explicit BackendMemory(uint32_t id) : id(id) {}
};

struct BackendGraphBuilder : BackendGraphBuilderBase
{
    const eisenjoch::Sink &sink;
    const slang::SourceManager &sources;
    slang::SourceRange source;
    std::vector<ParameterValue> attributes;

    BackendGraphBuilder(const eisenjoch::Sink &sink, const slang::SourceManager &sources)
        : sink(sink), sources(sources)
    {
    }

    std::unique_ptr<BackendGraphBuilder> start_new_graph(std::string_view);
    void finalize() {}
    void finish() const { sink.finish(sink.user, next_net - ir::Net::first_signal); }
    std::string new_id(std::string_view name) const { return std::string(name); }

    ir::Value Unop(ast::UnaryOperator op, ir::Value a, bool a_signed, uint64_t y_width) override;
    ir::Value Biop(ast::BinaryOperator op, ir::Value a, ir::Value b, bool a_signed, bool b_signed,
                   uint64_t y_width) override;
    ir::Value Demux(ir::Value a, ir::Value s) override;
    ir::Value Bwmux(ir::Value a, ir::Value b, ir::Value s) override;
    ir::Value Bmux(ir::Value a, ir::Value s) override;
    ir::Value Shift(ir::Value a, ir::Value s, bool s_signed, uint64_t result_width) override;
    ir::Value Shiftx(ir::Value a, ir::Value s, bool s_signed, uint64_t result_width) override;
    ir::Value Mux(ir::Value a, ir::Value b, ir::Net s) override;

    ir::Value add_placeholder_signal(uint64_t width, std::string_view name, bool public_name) override;
    void connect(ir::Value target, ir::Value source) override;
    void set_initialization(ir::Value signal, TritVector init_value) override;
    void add_input(std::string_view name, ir::Value signal) override;
    void add_output(std::string_view name, ir::Value signal) override;

    ir::Memory *add_memory(std::string_view name, uint64_t width, slang::ConstantRange range) override;
    void add_read_port(ir::Memory *memory, ir::Value address, ir::Value data) override;
    ir::WritePort *add_write_port(ir::Memory *memory, std::span<ir::WritePort *> preceding, bool clocked,
                                  bool clock_polarity, ir::Net clk, const ir::Value &enable,
                                  const ir::Value &address, const ir::Value &data) override;
    void add_memory_init(ir::Memory *memory, uint64_t bit_offset, bool big_endian, TritVector data) override;

    void add_instance(std::string_view cell_type, std::vector<PortConnection> ports) override;
    void instantiate_blackbox(std::string_view cell_type, std::string_view name,
                              std::span<PortConnection> port_connections,
                              std::span<ParameterValue> param_values) override;

    void add_dual_edge_aldff(const std::string &base_name, ir::Net clk, ir::Net aload, const ir::Value &d,
                             const ir::Value &q, const ir::Value &ad, bool aload_polarity) override;
    void add_dff(std::string_view name, const ir::Net clk, const ir::Value &d, const ir::Value &q,
                 bool clk_polarity) override;
    void add_dffe(std::string_view name, const ir::Net clk, const ir::Net en, const ir::Value &d,
                  const ir::Value &q, bool clk_polarity, bool en_polarity) override;
    void add_aldff(std::string_view name, const ir::Net clk, const ir::Net aload, const ir::Value &d,
                   const ir::Value &q, const ir::Value &ad, bool clk_polarity, bool aload_polarity) override;
    void add_aldffe(std::string_view name, const ir::Net clk, const ir::Net en, const ir::Net aload,
                    const ir::Value &d, const ir::Value &q, const ir::Value &ad, bool clk_polarity,
                    bool en_polarity, bool aload_polarity) override;
    void add_dffsre(std::string_view name, const ir::Net clk, const ir::Net en, const ir::Net set,
                    const ir::Net clear, const ir::Value &d, const ir::Value &q, bool clk_polarity,
                    bool set_polarity, bool clear_polarity, bool set_over_clear) override;

private:
    uint32_t next_net = ir::Net::first_signal;
    std::vector<std::unique_ptr<BackendMemory>> memories;

    ir::Value fresh(uint64_t width);
    ir::Value select_tree(ir::Value words, const ir::Value &select);
    void locate();
    void emit_flip_flop(const eisenjoch::FlipFlop &flip_flop);
    void emit_instance(std::string_view module, std::string_view name, bool black_box,
                       std::span<PortConnection> ports, std::span<ParameterValue> parameters);
};

class AttributeGuard
{
public:
    explicit AttributeGuard(GraphBuilder &graph) : builder(*graph.backend), source(builder.source)
    {
        attributes.swap(builder.attributes);
    }
    ~AttributeGuard()
    {
        builder.source = source;
        attributes.swap(builder.attributes);
    }
    AttributeGuard(const AttributeGuard &) = delete;
    AttributeGuard &operator=(const AttributeGuard &) = delete;

    void set(std::string_view, std::string_view) {}
    void set_source(slang::SourceRange source) { builder.source = source; }
    void add(BackendGraphBuilderBase::ParameterValue attribute) { builder.attributes.push_back(std::move(attribute)); }

private:
    BackendGraphBuilder &builder;
    slang::SourceRange source;
    std::vector<BackendGraphBuilderBase::ParameterValue> attributes;
};

}
