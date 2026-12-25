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
	.READ_WIDTH_B(0), \
	.WRITE_WIDTH_A(0), \
	.WRITE_WIDTH_B(WIDTH), \
	.WRITE_MODE_A(MODE), \
	.WRITE_MODE_B(MODE), \
	.DOA_REG(0), \
	.DOB_REG(0), \
	.INIT_A(register_value(START[HALF-1:0])), \
	.INIT_B(register_value(START[WIDTH-1:HALF])), \
	.SRVAL_A(register_value(RESET[HALF-1:0])), \
	.SRVAL_B(register_value(RESET[WIDTH-1:HALF])), \
	.RAM_MODE("SDP")

`define PINS \
	.CLKARDCLK(CLK_R), \
	.CLKBWRCLK(CLK_W), \
	.ENARDEN(EN_R), \
	.ENBWREN(EN_W), \
	.RSTRAMARSTRAM(RST), \
	.RSTRAMB(1'b0), \
	.REGCEAREGCE(1'b0), \
	.REGCEB(1'b0), \
	.RSTREGARSTREG(1'b0), \
	.RSTREGB(1'b0), \
	.WEA(0), \
	.WEBWE(WE)

module \$block_ram_simple_dual #(
	parameter SIZE = 15, WIDTH = 72,
	parameter READ_FIRST = 0,
	parameter [WIDTH-1:0] START = 0, RESET = 0,
	localparam LANES = WIDTH / 9, ADDRESS = 9
) (
	input CLK_W, EN_W,
	input [ADDRESS-1:0] ADDR_W,
	input [LANES-1:0] WE,
	input [WIDTH-1:0] WD,
	input CLK_R, EN_R, RST,
	input [ADDRESS-1:0] ADDR_R,
	output [WIDTH-1:0] RD
);
	localparam string MODE = READ_FIRST ? "READ_FIRST" : "WRITE_FIRST";
	localparam HALF = WIDTH / 2;

	function [35:0] register_value(input [HALF-1:0] word);
		integer i;
		for (i = 0; i < LANES / 2; i = i + 1) begin
			register_value[8 * i +: 8] = word[9 * i +: 8];
			register_value[4 * LANES + i] = word[9 * i + 8];
		end
	endfunction

	wire [8*LANES-1:0] DI, DO;
	wire [LANES-1:0] DIP, DOP;
	genvar i;
	generate for (i = 0; i < LANES; i = i + 1) begin
		assign {DIP[i], DI[8 * i +: 8]} = WD[9 * i +: 9];
		assign RD[9 * i +: 9] = {DOP[i], DO[8 * i +: 8]};
	end endgenerate

	generate if (SIZE == 14) begin
		RAMB18E1 #(
			`PARAMETERS
		) _TECHMAP_REPLACE_ (
			`PINS,
			.ADDRARDADDR({ADDR_R, 5'b0}),
			.ADDRBWRADDR({ADDR_W, 5'b0}),
			.DIADI(DI[15:0]),
			.DIBDI(DI[31:16]),
			.DIPADIP(DIP[1:0]),
			.DIPBDIP(DIP[3:2]),
			.DOADO(DO[15:0]),
			.DOBDO(DO[31:16]),
			.DOPADOP(DOP[1:0]),
			.DOPBDOP(DOP[3:2])
		);
	end else begin
		RAMB36E1 #(
			`PARAMETERS,
			.RAM_EXTENSION_A("NONE"),
			.RAM_EXTENSION_B("NONE")
		) _TECHMAP_REPLACE_ (
			`PINS,
			.ADDRARDADDR({1'b1, ADDR_R, 6'b0}),
			.ADDRBWRADDR({1'b1, ADDR_W, 6'b0}),
			.DIADI(DI[31:0]),
			.DIBDI(DI[63:32]),
			.DIPADIP(DIP[3:0]),
			.DIPBDIP(DIP[7:4]),
			.DOADO(DO[31:0]),
			.DOBDO(DO[63:32]),
			.DOPADOP(DOP[3:0]),
			.DOPBDOP(DOP[7:4])
		);
	end endgenerate
endmodule
