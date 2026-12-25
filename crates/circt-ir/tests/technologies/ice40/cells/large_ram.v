/// Large RAM with one port that reads or writes. A write leaves the output unknown.
module \$large_ram (
	input [15:0] UNKNOWN,
	input CLK, EN,
	input [3:0] WE,
	input [13:0] ADDR,
	input [15:0] WD,
	output reg [15:0] RD
);
	reg [15:0] words [0:16383];
	always @(posedge CLK) if (EN) begin
		for (int i = 0; i < 4; i = i + 1)
			if (WE[i]) words[ADDR][i * 4 +: 4] <= WD[i * 4 +: 4];
		RD <= WE ? UNKNOWN : words[ADDR];
	end
endmodule
