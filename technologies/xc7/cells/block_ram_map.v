/*
 *  yosys -- Yosys Open SYnthesis Suite
 *
 *  Copyright (C) 2012  Claire Xenia Wolf <claire@yosyshq.com>
 *
 *  Permission to use, copy, modify, and/or distribute this software for any
 *  purpose with or without fee is hereby granted, provided that the above
 *  copyright notice and this permission notice appear in all copies.
 *
 *  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 *  WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 *  MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 *  ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 *  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 *  ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 *  OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 *
 */

`define PARAMETERS \
	.READ_WIDTH_A(WIDTH), \
	.WRITE_WIDTH_A(WIDTH), \
	.WRITE_MODE_A(MODE_A), \
	.DOA_REG(0), \
	.INIT_A(register_value(START_A)), \
	.SRVAL_A(register_value(RESET_A)), \
	.READ_WIDTH_B(WIDTH), \
	.WRITE_WIDTH_B(WIDTH), \
	.WRITE_MODE_B(MODE_B), \
	.DOB_REG(0), \
	.INIT_B(register_value(START_B)), \
	.SRVAL_B(register_value(RESET_B)), \
	.RAM_MODE("TDP")

`define PINS \
	.CLKARDCLK(CLK_A), \
	.ENARDEN(EN_A), \
	.RSTRAMARSTRAM(RST_A), \
	.REGCEAREGCE(1'b0), \
	.RSTREGARSTREG(1'b0), \
	.WEA({4 / LANES{WE_A}}), \
	.DIADI(DI_A), \
	.DIPADIP(DIP_A), \
	.CLKBWRCLK(CLK_B), \
	.ENBWREN(EN_B), \
	.RSTRAMB(RST_B), \
	.REGCEB(1'b0), \
	.RSTREGB(1'b0), \
	.WEBWE({4'b0, {4 / LANES{WE_B}}}), \
	.DIBDI(DI_B), \
	.DIPBDIP(DIP_B)

module \$block_ram #(
	parameter SIZE = 15, WIDTH = 36,
	parameter [1:0] WRITE_MODE_A = 0, WRITE_MODE_B = 0,
	parameter [WIDTH-1:0] START_A = 0, START_B = 0, RESET_A = 0, RESET_B = 0,
	localparam LANES = (WIDTH + 8) / 9, ADDRESS = SIZE - $clog2(WIDTH + 1) + 1
) (
	input CLK_A, EN_A, RST_A,
	input [ADDRESS-1:0] ADDR_A,
	input [LANES-1:0] WE_A,
	input [WIDTH-1:0] WD_A,
	output [WIDTH-1:0] RD_A,
	input CLK_B, EN_B, RST_B,
	input [ADDRESS-1:0] ADDR_B,
	input [LANES-1:0] WE_B,
	input [WIDTH-1:0] WD_B,
	output [WIDTH-1:0] RD_B
);
	localparam string NO_CHANGE = SIZE == 16 ? "WRITE_FIRST" : "NO_CHANGE";
	localparam string MODE_A = WRITE_MODE_A >= 2 ? "READ_FIRST" : WRITE_MODE_A == 1 ? "WRITE_FIRST" : NO_CHANGE;
	localparam string MODE_B = WRITE_MODE_B >= 2 ? "READ_FIRST" : WRITE_MODE_B == 1 ? "WRITE_FIRST" : NO_CHANGE;

	function [35:0] parity_last(input [35:0] word);
		integer i;
		if (WIDTH < 9) parity_last = word;
		else for (i = 0; i < 4; i = i + 1) begin
			parity_last[8 * i +: 8] = word[9 * i +: 8];
			parity_last[32 + i] = word[9 * i + 8];
		end
	endfunction

	function [35:0] bytes(input [35:0] word);
		integer i;
		if (WIDTH < 9) bytes = word;
		else for (i = 0; i < 4; i = i + 1)
			bytes[9 * i +: 9] = {word[32 + i], word[8 * i +: 8]};
	endfunction

	function [35:0] register_value(input [35:0] word);
		reg [35:0] split;
		begin
			split = parity_last(word);
			register_value = split[35:32] << 8 * LANES | split[31:0];
		end
	endfunction

	wire [15:0] address_a = ADDR_A << SIZE - ADDRESS;
	wire [15:0] address_b = ADDR_B << SIZE - ADDRESS;
	wire [31:0] DI_A, DI_B, DO_A, DO_B;
	wire [3:0] DIP_A, DIP_B, DOP_A, DOP_B;
	assign {DIP_A, DI_A} = parity_last(WD_A);
	assign {DIP_B, DI_B} = parity_last(WD_B);
	assign RD_A = bytes({DOP_A, DO_A});
	assign RD_B = bytes({DOP_B, DO_B});

	generate if (SIZE == 14) begin
		RAMB18E1 #(
			`PARAMETERS
		) _TECHMAP_REPLACE_ (
			`PINS,
			.DOADO(DO_A),
			.DOPADOP(DOP_A),
			.DOBDO(DO_B),
			.DOPBDOP(DOP_B),
			.ADDRARDADDR(address_a[13:0]),
			.ADDRBWRADDR(address_b[13:0])
		);
	end else if (SIZE == 15) begin
		RAMB36E1 #(
			`PARAMETERS,
			.RAM_EXTENSION_A("NONE"),
			.RAM_EXTENSION_B("NONE")
		) _TECHMAP_REPLACE_ (
			`PINS,
			.DOADO(DO_A),
			.DOPADOP(DOP_A),
			.DOBDO(DO_B),
			.DOPBDOP(DOP_B),
			.ADDRARDADDR({1'b1, address_a[14:0]}),
			.ADDRBWRADDR({1'b1, address_b[14:0]})
		);
	end else begin
		wire cascade_a, cascade_b;
		RAMB36E1 #(
			`PARAMETERS,
			.RAM_EXTENSION_A("LOWER"),
			.RAM_EXTENSION_B("LOWER")
		) lower (
			`PINS,
			.ADDRARDADDR(address_a),
			.ADDRBWRADDR(address_b),
			.CASCADEOUTA(cascade_a),
			.CASCADEOUTB(cascade_b)
		);
		RAMB36E1 #(
			`PARAMETERS,
			.RAM_EXTENSION_A("UPPER"),
			.RAM_EXTENSION_B("UPPER")
		) upper (
			`PINS,
			.DOADO(DO_A),
			.DOPADOP(DOP_A),
			.DOBDO(DO_B),
			.DOPBDOP(DOP_B),
			.ADDRARDADDR(address_a),
			.ADDRBWRADDR(address_b),
			.CASCADEINA(cascade_a),
			.CASCADEINB(cascade_b)
		);
	end endgenerate
endmodule
