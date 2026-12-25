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

module \$lut_ram_simple_dual #(parameter ADDRESS = 5, WIDTH = 6) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_W, ADDR_R,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_R
);
	generate case (ADDRESS)
	5: RAM32M _TECHMAP_REPLACE_ (
		.ADDRA(ADDR_R), .ADDRB(ADDR_R), .ADDRC(ADDR_R), .ADDRD(ADDR_W),
		.DOA(RD_R[5:4]), .DOB(RD_R[3:2]), .DOC(RD_R[1:0]),
		.DIA(WD[5:4]), .DIB(WD[3:2]), .DIC(WD[1:0]),
		.WE(WE), .WCLK(CLK)
	);
	6: RAM64M _TECHMAP_REPLACE_ (
		.ADDRA(ADDR_R), .ADDRB(ADDR_R), .ADDRC(ADDR_R), .ADDRD(ADDR_W),
		.DOA(RD_R[2]), .DOB(RD_R[1]), .DOC(RD_R[0]),
		.DIA(WD[2]), .DIB(WD[1]), .DIC(WD[0]),
		.WE(WE), .WCLK(CLK)
	);
	endcase endgenerate
endmodule
