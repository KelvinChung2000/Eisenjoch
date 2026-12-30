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

module \$lut_ram_dual #(
	parameter ADDRESS = 5, WIDTH = 4,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_A, ADDR_B,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_A, RD_B
);
	function [63:0] pairs(input integer low);
		integer i;
		for (i = 0; i < 32; i = i + 1) pairs[2 * i +: 2] = CONTENTS[i * WIDTH + low +: 2];
	endfunction

	generate case (ADDRESS)
	5: RAM32M #(
		.INIT_A(pairs(2)), .INIT_B(pairs(2)), .INIT_C(pairs(0)), .INIT_D(pairs(0))
	) _TECHMAP_REPLACE_ (
		.ADDRA(ADDR_B), .ADDRB(ADDR_A), .ADDRC(ADDR_B), .ADDRD(ADDR_A),
		.DOA(RD_B[3:2]), .DOB(RD_A[3:2]), .DOC(RD_B[1:0]), .DOD(RD_A[1:0]),
		.DIA(WD[3:2]), .DIB(WD[3:2]), .DIC(WD[1:0]), .DID(WD[1:0]),
		.WE(WE), .WCLK(CLK)
	);
	6: RAM64X1D #(
		.INIT(CONTENTS)
	) _TECHMAP_REPLACE_ (
		.A0(ADDR_A[0]), .A1(ADDR_A[1]), .A2(ADDR_A[2]), .A3(ADDR_A[3]), .A4(ADDR_A[4]), .A5(ADDR_A[5]),
		.DPRA0(ADDR_B[0]), .DPRA1(ADDR_B[1]), .DPRA2(ADDR_B[2]), .DPRA3(ADDR_B[3]), .DPRA4(ADDR_B[4]), .DPRA5(ADDR_B[5]),
		.D(WD), .SPO(RD_A), .DPO(RD_B),
		.WE(WE), .WCLK(CLK)
	);
	7: RAM128X1D #(
		.INIT(CONTENTS)
	) _TECHMAP_REPLACE_ (
		.A(ADDR_A), .DPRA(ADDR_B), .D(WD), .SPO(RD_A), .DPO(RD_B),
		.WE(WE), .WCLK(CLK)
	);
	endcase endgenerate
endmodule
